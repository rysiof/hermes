//! The whole of the stack below the socket calls: interfaces, Ethernet, ARP, IP of both versions, ICMP,
//! neighbour discovery, reassembly, UDP and TCP sockets, and the DHCP client, all driven from one
//! [`Stack::poll`], which takes the time and the devices as arguments.
//!
//! **One thread does everything.** Socket calls change the sockets and nothing else. All frames in and out
//! happen in `poll`, so nothing in here waits for anything: a datagram whose neighbour isn't known yet stays
//! at the front of its socket's queue, and a TCP segment simply hasn't been sent yet. No frame queues up
//! behind an ARP lookup, and so there's no pool of them to run out.
//!
//! **A poll is bounded.** It takes at most `budget` frames from each device and from loopback, however many
//! are waiting, and says that more are there. Pacing that is the kernel's job, as it's what keeps a flood from
//! taking all of the CPU.
//!
//! What's built is chosen by [`Features`], whose constants fold away, and the sizes of everything are
//! const generics, so the kernel turns Kconfig into a type. See `kernel/src/net`.

use super::bridge::Fdb;
use super::checksum;
use super::datagram::DatagramQueue;
use super::dhcpv4;
use super::dhcpv6;
use super::forward::{self, Nat, NatError, Routes};
use super::mcast::{self, GroupError, Memberships};
use super::neighbour::{Lookup, NeighbourTable};
use super::reassembly::{Fragment, FragmentKey, Outcome, Reassembler};
use super::tcp::{self, Reset, State as TcpState, Tcb, TcpError};
use super::wire::*;
use core::marker::PhantomData;
use core::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

/// What goes in front of a transport's header: Ethernet with a VLAN tag, IPv6 and a fragment header, at most.
pub const HEADROOM: usize = ETHERNET_HEADER + VLAN_TAG + IPV6_HEADER + IPV6_FRAGMENT_HEADER;
/// The most data an Ethernet frame takes.
pub const ETHERNET_MTU: usize = 1500;
/// The largest frame, without its checksum.
pub const MAX_FRAME: usize = ETHERNET_HEADER + ETHERNET_MTU;

const TTL: u8 = 64;
const NDP_HOP_LIMIT: u8 = 255;
const EPHEMERAL_START: u16 = 49152;
const FRAGMENT_TIMEOUT_MS: u64 = 5000;
/// How many IPv6 addresses an interface can have, and how many routers it can know.
const V6_ADDRESSES: usize = 4;
const V6_ROUTERS: usize = 2;
/// How long to wait for someone to object to an address: RFC 4861's RETRANS_TIMER, with one attempt.
const DAD_WAIT_MS: u64 = 1000;
const RS_TRIES: u8 = 3;
const RS_INTERVAL_MS: u64 = 4000;
/// ICMP errors per second: RFC 1812's and RFC 4443's limit, so that nobody can use this as an amplifier.
const ICMP_ERRORS_PER_SECOND: u32 = 20;
/// Segments from one connection in one poll, so that one with a lot to say doesn't keep the others waiting.
const TCP_SEGMENTS_PER_POLL: usize = 16;
const PINGS: usize = 2;
const ICMP_ECHO_REQUEST: u8 = 8;
const ICMP_ECHO_REPLY: u8 = 0;
const ICMP_UNREACHABLE: u8 = 3;
const ICMP_PROTOCOL_UNREACHABLE: u8 = 2;
const ICMP_PORT_UNREACHABLE: u8 = 3;
const ICMP_NET_UNREACHABLE: u8 = 0;
const ICMP_FRAGMENTATION_NEEDED: u8 = 4;
const ICMP_TIME_EXCEEDED: u8 = 11;
const ICMPV6_NO_ROUTE: u8 = 0;
const ICMPV6_PACKET_TOO_BIG: u8 = 2;
const ICMPV6_TIME_EXCEEDED: u8 = 3;
const ICMPV6_UNREACHABLE: u8 = 1;
const ICMPV6_PORT_UNREACHABLE: u8 = 4;
const ICMPV6_ECHO_REQUEST: u8 = 128;
const ICMPV6_ECHO_REPLY: u8 = 129;
const NDP_RS: u8 = 133;
const NDP_RA: u8 = 134;
const NDP_NS: u8 = 135;
const NDP_NA: u8 = 136;
const NDP_OPT_SOURCE_MAC: u8 = 1;
const NDP_OPT_TARGET_MAC: u8 = 2;
const NDP_OPT_PREFIX: u8 = 3;
const NDP_OPT_DNS: u8 = 25;
const ALL_NODES: Ipv6Addr = Ipv6Addr::new(0xff02, 0, 0, 0, 0, 0, 0, 1);
const ALL_ROUTERS: Ipv6Addr = Ipv6Addr::new(0xff02, 0, 0, 0, 0, 0, 0, 2);
/// What a datagram to a group goes out with unless its socket says otherwise, so that it stays on the link:
/// Zephyr's `NET_INITIAL_MCAST_TTL` and `NET_INITIAL_MCAST_HOP_LIMIT`, and Linux's, default.
const MULTICAST_TTL: u8 = 1;
/// How many groups one UDP socket can be in, by [`Stack::udp_join`].
pub const SOCKET_GROUPS: usize = 4;
/// How long a path MTU learned lasts: RFC 1191 §6.3's and RFC 8201 §4's ten minutes.
const PMTU_LIFETIME_MS: u64 = 10 * 60 * 1000;
/// The least a path MTU is believed to be: IPv4's 576 every host takes (RFC 791), whatever a router says,
/// so that nobody can have this send in pieces of 68; and IPv6's 1280 (RFC 8200 §5).
pub const PMTU_LEAST_V4: u16 = 576;
pub const PMTU_LEAST_V6: u16 = 1280;
/// The least a link that carries IPv4 can take at once (RFC 791).
const LINK_LEAST_V4: u16 = 68;

/// Membership messages sent in one poll, at most.
const MEMBERSHIP_MESSAGES_PER_POLL: usize = 8;

/// What's built in. Each is a constant so that code for what's off is never instantiated.
pub trait Features {
    const IPV4: bool;
    const IPV6: bool;
    const UDP: bool;
    const TCP: bool;
    const LOOPBACK: bool;
    const DHCPV4: bool;
    const IPV4_FRAGMENT: bool;
    const IPV6_FRAGMENT: bool;
    const IPV6_DAD: bool;
    /// IGMP's reports of the IPv4 groups joined, and its answers to queries: `NET_IPV4_IGMP`.
    const IGMP: bool;
    /// IGMPv3 rather than version 2: `NET_IPV4_IGMPV3`.
    const IGMPV3: bool;
    /// `NET_IPV4_IGMP_ROBUSTNESS`: how many times a join or a leave is said.
    const IGMP_ROBUSTNESS: u8;
    /// MLD's, for IPv6: `NET_IPV6_MLD`.
    const MLD: bool;
    /// Whether an MLDv1 querier is answered in version 1: `NET_IPV6_MLD_V1_COMPAT`.
    const MLD_V1_COMPAT: bool;
    const MLD_ROBUSTNESS: u8;
    /// A DHCPv6 client: `NET_DHCPV6`.
    const DHCPV6: bool;
    /// IPv4 routes of its own, beyond each interface's network and gateway: `NET_IPV4_ROUTE`.
    const IPV4_ROUTE: bool = false;
    /// IPv6's: `NET_IPV6_ROUTE`.
    const IPV6_ROUTE: bool = false;
    /// Forwarding IPv4 between interfaces, as a router: `NET_IPV4_FORWARDING`.
    const IPV4_FORWARDING: bool = false;
    /// And IPv6: `NET_IPV6_FORWARDING`.
    const IPV6_FORWARDING: bool = false;
    /// Masquerading what's forwarded out of an interface as its own: `NET_IPV4_NAT`.
    const IPV4_NAT: bool = false;
    /// IEEE 802.1Q's virtual LANs, each an interface of its own on its device: `NET_VLAN`.
    const VLAN: bool = false;
    /// An Ethernet bridge of interfaces: `NET_ETHERNET_BRIDGE`.
    const BRIDGE: bool = false;
    /// How long a learned address lasts with nothing from it, in milliseconds:
    /// `NET_ETHERNET_BRIDGE_FDB_AGEING_TIME`.
    const BRIDGE_AGEING_MS: u64 = 300_000;
    /// Packet sockets: `NET_SOCKETS_PACKET`.
    const PACKET: bool = false;
    /// Every frame in and out sent to a collector over UDP: `NET_CAPTURE`.
    const CAPTURE: bool = false;
    /// IPv4's path MTU discovery from ICMP's fragmentation needed: `NET_IPV4_PMTU`.
    const IPV4_PMTU: bool = false;
    /// IPv6's from ICMPv6's packet too big: `NET_IPV6_PMTU`.
    const IPV6_PMTU: bool = false;
}

/// All of it but forwarding, which makes a host a router, for tests.
pub struct AllFeatures;

impl Features for AllFeatures {
    const IPV4: bool = true;
    const IPV6: bool = true;
    const UDP: bool = true;
    const TCP: bool = true;
    const LOOPBACK: bool = true;
    const DHCPV4: bool = true;
    const IPV4_FRAGMENT: bool = true;
    const IPV6_FRAGMENT: bool = true;
    const IPV6_DAD: bool = true;
    const IGMP: bool = true;
    const IGMPV3: bool = true;
    const IGMP_ROBUSTNESS: u8 = 2;
    const MLD: bool = true;
    const MLD_V1_COMPAT: bool = true;
    const MLD_ROBUSTNESS: u8 = 2;
    const DHCPV6: bool = true;
    const IPV4_ROUTE: bool = true;
    const IPV6_ROUTE: bool = true;
    const VLAN: bool = true;
    const BRIDGE: bool = true;
    const PACKET: bool = true;
    const CAPTURE: bool = true;
    const IPV4_PMTU: bool = true;
    const IPV6_PMTU: bool = true;
}

/// Why a device couldn't do something.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum LinkError {
    /// It's got no room, or is in use, and might not be soon.
    Busy,
    /// The frame's no good, and neither would any other like it be. It's lost.
    BadFrame,
    /// It's gone wrong and won't be back.
    Failed,
}

/// A device, as the stack sees it.
pub trait Link {
    /// Hands over a whole frame, from its destination address on.
    fn send(&mut self, frame: &[u8]) -> Result<(), LinkError>;
    /// Takes a frame if one has arrived, and returns its length.
    fn receive(&mut self, buffer: &mut [u8]) -> Result<Option<usize>, LinkError>;
}

/// An interface's IPv4 configuration.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Ipv4Config {
    pub address: Ipv4Addr,
    pub prefix: u8,
    pub gateway: Option<Ipv4Addr>,
    pub dns: Option<Ipv4Addr>,
}

impl Ipv4Config {
    fn mask(&self) -> u32 {
        u32::MAX.checked_shl(32 - u32::from(self.prefix.min(32))).unwrap_or(0)
    }

    fn on_link(&self, address: Ipv4Addr) -> bool {
        u32::from(address) & self.mask() == u32::from(self.address) & self.mask()
    }

    fn broadcast(&self) -> Ipv4Addr {
        Ipv4Addr::from(u32::from(self.address) | !self.mask())
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum V6State {
    Free,
    /// Waiting to see if anyone objects, until this time, having asked or not.
    Tentative {
        until: u64,
        asked: bool,
    },
    Preferred,
    /// Someone already has it, so it's never to be used.
    Duplicate,
}

#[derive(Clone, Copy, Debug)]
struct V6Address {
    address: Ipv6Addr,
    prefix: u8,
    state: V6State,
    valid_until: u64,
}

#[derive(Clone, Copy, Debug)]
struct V6Router {
    address: Ipv6Addr,
    until: u64,
}

/// One network interface.
#[derive(Clone, Copy, Debug)]
struct Interface {
    present: bool,
    failed: bool,
    /// A link with only one other end and no link-layer addresses, such as PPP's: its frames are IP packets.
    point_to_point: bool,
    mac: [u8; 6],
    ipv4: Option<Ipv4Config>,
    dhcp: Option<dhcpv4::Client>,
    dhcp6: Option<dhcpv6::Client>,
    /// The address DHCPv6 gave, which is its to take away.
    dhcp6_address: Option<Ipv6Addr>,
    v6: [V6Address; V6_ADDRESSES],
    routers: [Option<V6Router>; V6_ROUTERS],
    v6_dns: Option<Ipv6Addr>,
    rs_tries: u8,
    rs_next: u64,
    /// The most an IP packet sent on it can be: `net_if_set_mtu`'s.
    mtu: u16,
    /// What's forwarded out of it goes from its own address, by the NAT.
    masquerade: bool,
    /// What it is besides an interface of its own device: one byte and a tag, so that it costs little.
    role: Option<Role>,
}

/// An interface that's a VLAN's, a bridge, or a bridge's port.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Role {
    /// A virtual LAN's: the interface whose device it's on, and its tag.
    Vlan(u8, u16),
    /// A port of this bridge's: what it takes in is the bridge's to forward, and none of its own.
    PortOf(u8),
    /// A bridge, whose frames go out of its ports.
    Bridge,
}

const NO_V6: V6Address = V6Address {
    address: Ipv6Addr::UNSPECIFIED,
    prefix: 0,
    state: V6State::Free,
    valid_until: 0,
};

impl Interface {
    const fn new() -> Self {
        Self {
            present: false,
            failed: false,
            point_to_point: false,
            mac: [0; 6],
            ipv4: None,
            dhcp: None,
            dhcp6: None,
            dhcp6_address: None,
            v6: [NO_V6; V6_ADDRESSES],
            routers: [None; V6_ROUTERS],
            v6_dns: None,
            rs_tries: 0,
            rs_next: 0,
            mtu: ETHERNET_MTU as u16,
            masquerade: false,
            role: None,
        }
    }

    fn vlan(&self) -> Option<(u8, u16)> {
        match self.role {
            Some(Role::Vlan(parent, vid)) => Some((parent, vid)),
            _ => None,
        }
    }

    fn port_of(&self) -> Option<u8> {
        match self.role {
            Some(Role::PortOf(bridge)) => Some(bridge),
            _ => None,
        }
    }

    fn is_bridge(&self) -> bool {
        self.role == Some(Role::Bridge)
    }

    /// Whether it's a link for IPv4 alone, as PPP's is with no IPV6CP here.
    fn is_ipv4_only(&self) -> bool {
        self.point_to_point && self.v6.iter().all(|a| a.state == V6State::Free)
    }

    fn has_v6(&self, address: Ipv6Addr) -> bool {
        self.v6
            .iter()
            .any(|a| a.address == address && matches!(a.state, V6State::Preferred))
    }

    fn v6_slot(&self, address: Ipv6Addr) -> Option<usize> {
        self.v6
            .iter()
            .position(|a| a.state != V6State::Free && a.address == address)
    }

    /// Whether a multicast address is one this interface should hear.
    fn hears_multicast(&self, address: Ipv6Addr) -> bool {
        address == ALL_NODES
            || self.v6.iter().any(|a| {
                a.state != V6State::Free && a.state != V6State::Duplicate && solicited_node(a.address) == address
            })
    }

    fn link_local(&self) -> Option<Ipv6Addr> {
        self.v6
            .iter()
            .find(|a| matches!(a.state, V6State::Preferred) && a.address.is_unicast_link_local())
            .map(|a| a.address)
    }

    fn global_v6(&self) -> Option<Ipv6Addr> {
        self.v6
            .iter()
            .find(|a| matches!(a.state, V6State::Preferred) && !a.address.is_unicast_link_local())
            .map(|a| a.address)
    }
}

fn v6_on_link(a: Ipv6Addr, b: Ipv6Addr, prefix: u8) -> bool {
    let (a, b) = (u128::from(a), u128::from(b));
    let mask = u128::MAX.checked_shl(128 - u32::from(prefix.min(128))).unwrap_or(0);
    a & mask == b & mask
}

/// Why a socket call can't do what's asked.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SocketError {
    /// That's not a socket there's any such thing as, here.
    BadHandle,
    /// All of them are in use.
    NoSockets,
    /// Something else has that port.
    AddressInUse,
    /// This image doesn't have that version of IP or that protocol.
    Unsupported,
    /// There's no way from here to there.
    NoRoute,
    /// Try again later: nothing to read, or no room to write.
    WouldBlock,
    /// A datagram too long for this socket's buffers.
    TooLong,
    /// It isn't connected, or it's been shut down.
    NotConnected,
    /// It's in the wrong state for that: connected already, for example.
    InvalidState,
    /// The far end refused.
    Refused,
    /// The far end reset it.
    Reset,
    /// The far end stopped answering, or there's no answer at the address looked for.
    TimedOut,
}

impl From<TcpError> for SocketError {
    fn from(error: TcpError) -> Self {
        match error {
            TcpError::WouldBlock => Self::WouldBlock,
            TcpError::NotConnected => Self::NotConnected,
            TcpError::Refused => Self::Refused,
            TcpError::Reset => Self::Reset,
            TcpError::TimedOut => Self::TimedOut,
        }
    }
}

fn group_error(error: GroupError) -> SocketError {
    match error {
        GroupError::NotMulticast => SocketError::Unsupported,
        GroupError::Full => SocketError::NoSockets,
        GroupError::NotMember => SocketError::InvalidState,
    }
}

/// A TCP socket, as those who hold one refer to it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct TcpHandle(pub usize);
/// A UDP socket.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct UdpHandle(pub usize);
/// A packet socket.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct PacketHandle(pub usize);

/// `ETH_P_ALL`: a packet socket of this protocol takes every frame, whatever its type.
pub const ETH_P_ALL: u16 = 0x0003;

/// What a packet socket reads and writes, as `SOCK_RAW` and `SOCK_DGRAM` of `AF_PACKET` do.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PacketKind {
    /// Whole frames, from the destination address on.
    Raw,
    /// What's after the Ethernet header, with who it's from and its type said apart.
    Datagram,
}

/// Where a frame came from or is going: `sockaddr_ll`'s interface, protocol and address.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct LinkAddr {
    pub iface: usize,
    pub protocol: u16,
    pub mac: [u8; 6],
}

impl LinkAddr {
    /// As a queue's address: the Ethernet address and protocol in an IPv6 address, the interface as its port.
    fn encode(self) -> SocketAddr {
        let mut octets = [0; 16];
        octets[..6].copy_from_slice(&self.mac);
        octets[6..8].copy_from_slice(&self.protocol.to_be_bytes());
        SocketAddr::new(IpAddr::V6(Ipv6Addr::from(octets)), self.iface as u16)
    }

    fn decode(address: SocketAddr) -> Self {
        let octets = match address.ip() {
            IpAddr::V6(ip) => ip.octets(),
            IpAddr::V4(_) => [0; 16],
        };
        let mut mac = [0; 6];
        mac.copy_from_slice(&octets[..6]);
        Self {
            iface: usize::from(address.port()),
            protocol: u16::from_be_bytes([octets[6], octets[7]]),
            mac,
        }
    }
}

/// A packet socket.
#[derive(Clone, Copy, Debug)]
struct PacketSlot<const BUF: usize> {
    open: bool,
    kind: PacketKind,
    /// The interface it's bound to, or any.
    iface: Option<u8>,
    /// The type of frame it takes, or [`ETH_P_ALL`].
    protocol: u16,
    /// Whole frames that came in, each with its interface as its address's port.
    rx: DatagramQueue<BUF>,
    /// What's to go: whole frames for a raw socket, payloads for a datagram one, each with where to.
    tx: DatagramQueue<BUF>,
}

/// A ping in progress.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct PingHandle(usize);

/// What's possible with a socket without waiting.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Readiness {
    pub readable: bool,
    pub writable: bool,
    pub failed: bool,
}

/// A count of everything that happened, for tests and for anyone curious.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Stats {
    pub frames_in: u32,
    pub frames_out: u32,
    /// Frames for some other host on the link.
    pub not_for_us: u32,
    /// Frames that can't be parsed, or that claim impossible things.
    pub malformed: u32,
    pub unknown_ethertype: u32,
    /// Packets for this host, of a version or protocol it doesn't have.
    pub unknown_protocol: u32,
    /// Datagrams for a port nobody has.
    pub udp_no_socket: u32,
    /// Datagrams lost for want of room in a socket's queue.
    pub udp_queue_full: u32,
    /// Datagrams given up on for lack of a neighbour.
    pub udp_undeliverable: u32,
    /// Segments for a connection there isn't.
    pub tcp_no_socket: u32,
    /// New connections turned away for a full backlog, or no socket.
    pub tcp_refused_syn: u32,
    pub resets_sent: u32,
    pub echo_requests: u32,
    pub icmp_errors_sent: u32,
    pub icmp_errors_limited: u32,
    pub reassembled: u32,
    pub fragments_dropped: u32,
    /// Frames that had to wait, as a device had no room.
    pub frames_blocked: u32,
    /// Packets forwarded from one interface to another, or back out of the same one.
    pub forwarded: u32,
    /// Packets that would have been forwarded, but weren't: no route, no neighbour yet, too big, or
    /// nothing the NAT can translate.
    pub forward_dropped: u32,
    /// Packets whose TTL or hop limit ran out here.
    pub ttl_exceeded: u32,
    /// Frames tagged for a VLAN this host has no interface on.
    pub vlan_unknown: u32,
    /// Frames a bridge sent on out of a port: to one, or flooded to all but where they came from.
    pub bridged: u32,
    /// Frames that weren't captured, as the capture's queue was full.
    pub capture_dropped: u32,
}

impl Stats {
    const fn new() -> Self {
        Self {
            frames_in: 0,
            frames_out: 0,
            not_for_us: 0,
            malformed: 0,
            unknown_ethertype: 0,
            unknown_protocol: 0,
            udp_no_socket: 0,
            udp_queue_full: 0,
            udp_undeliverable: 0,
            tcp_no_socket: 0,
            tcp_refused_syn: 0,
            resets_sent: 0,
            echo_requests: 0,
            icmp_errors_sent: 0,
            icmp_errors_limited: 0,
            reassembled: 0,
            fragments_dropped: 0,
            frames_blocked: 0,
            forwarded: 0,
            forward_dropped: 0,
            ttl_exceeded: 0,
            vlan_unknown: 0,
            bridged: 0,
            capture_dropped: 0,
        }
    }
}

/// What came of one call to [`Stack::poll`].
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct PollReport {
    /// Frames that came in.
    pub received: usize,
    /// Whether the budget ran out with a device maybe having more, or something has only just been
    /// looped back and is waiting too.
    pub more: bool,
    /// Whether something had to wait for a device to have room.
    pub blocked: bool,
    /// Whether an interface's addresses have changed.
    pub addresses_changed: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Next {
    Loopback,
    Ethernet { iface: usize, mac: [u8; 6] },
    PointToPoint { iface: usize },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Route {
    next: Next,
    src: IpAddr,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TxError {
    /// Nothing says how to get there.
    NoRoute,
    /// Finding out where it is. Try again later.
    Resolving,
    /// Asked, and nobody answered.
    Unreachable,
    /// A device has no room. Nothing's been done.
    Busy,
    /// The device has failed, or part of a fragmented datagram couldn't go. It's lost.
    Lost,
}

/// A UDP socket.
#[derive(Clone, Copy, Debug)]
struct UdpSlot<const BUF: usize> {
    open: bool,
    /// Closed with datagrams still queued, which go before the slot is anyone else's: `send_to` having taken
    /// one is a promise that it goes, as in Zephyr or Linux, whoever closes the socket meanwhile.
    draining: bool,
    local_ip: Option<IpAddr>,
    port: u16,
    remote: Option<SocketAddr>,
    rx: DatagramQueue<BUF>,
    tx: DatagramQueue<BUF>,
    /// A datagram went nowhere, which the next send hears about.
    undeliverable: bool,
    /// What datagrams to groups go out with.
    multicast_ttl: u8,
    /// The groups it's joined, by interface, to be left when it's closed.
    joined: [Option<(u8, IpAddr)>; SOCKET_GROUPS],
}

/// A TCP socket.
#[derive(Clone, Copy, Debug)]
struct TcpSlot<const TX: usize, const RX: usize> {
    open: bool,
    /// It came from this listener, and nobody's accepted it yet.
    parent: Option<usize>,
    backlog: usize,
    local_ip: Option<IpAddr>,
    port: u16,
    remote: Option<SocketAddr>,
    tcb: Tcb<TX, RX>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PingState {
    Free,
    ToSend,
    Waiting,
    Replied,
}

#[derive(Clone, Copy, Debug)]
struct Ping {
    state: PingState,
    target: IpAddr,
    id: u16,
    seq: u16,
    length: usize,
    sent_at: u64,
    rtt: u64,
}

struct Ctx<'a, 'l> {
    now: u64,
    links: &'a mut [Option<&'l mut dyn Link>],
    tx: &'a mut [u8],
    reassembly: &'a mut [u8],
    blocked: bool,
    addresses_changed: bool,
    /// Whether the frame being looked at was sent to this interface's own Ethernet address, rather than to a
    /// group or everyone: only that is forwarded.
    to_our_mac: bool,
    /// The capture's own datagrams are going out, which aren't captured, or there'd be no end to it.
    capturing_capture: bool,
}

/// The buffers one poll works in. They're apart from the stack to let it use them and itself at once,
/// and only one poll can ever happen at a time. `rx` takes a frame, `tx` takes [`Stack::TX_BUFFER`], and
/// `reassembly` the most that reassembly does.
pub struct Buffers<'a> {
    pub rx: &'a mut [u8],
    pub tx: &'a mut [u8],
    pub reassembly: &'a mut [u8],
}

/// The stack. `IFACES` devices, `TCPS` TCP sockets with `TCP_TX` and `TCP_RX` bytes each way, `UDPS` UDP
/// sockets with `UDP_BUF` each way, `NEIGHBOURS` entries for each version of IP, `FRAG_SLOTS` datagrams being
/// reassembled at up to `FRAG_SIZE` bytes, `LOOP_BYTES` of loopback queue, `GROUPS` multicast groups for each
/// interface, `ROUTES` routes of both versions, and `FLOWS` flows through the NAT.
pub struct Stack<
    F,
    const IFACES: usize,
    const TCPS: usize,
    const TCP_TX: usize,
    const TCP_RX: usize,
    const UDPS: usize,
    const UDP_BUF: usize,
    const NEIGHBOURS: usize,
    const FRAG_SLOTS: usize,
    const FRAG_SIZE: usize,
    const LOOP_BYTES: usize,
    const GROUPS: usize,
    const ROUTES: usize,
    const FLOWS: usize,
    const FDB: usize,
    const PACKETS: usize,
    const PMTUS: usize,
> {
    ifaces: [Interface; IFACES],
    tcp: [TcpSlot<TCP_TX, TCP_RX>; TCPS],
    udp: [UdpSlot<UDP_BUF>; UDPS],
    arp: NeighbourTable<(u8, Ipv4Addr), NEIGHBOURS>,
    ndp: NeighbourTable<(u8, Ipv6Addr), NEIGHBOURS>,
    fragments: Reassembler<FRAG_SLOTS, FRAG_SIZE>,
    loopback: DatagramQueue<LOOP_BYTES>,
    pings: [Ping; PINGS],
    /// Each interface's multicast groups, by IGMP and MLD.
    groups: [Memberships<GROUPS>; IFACES],
    /// Routes beyond each interface's own network and gateway.
    routes: Routes<ROUTES>,
    /// Masquerading's flows.
    nat: Nat<FLOWS>,
    /// The bridge's forwarding database.
    fdb: Fdb<FDB>,
    /// Packet sockets, whose queues are as long as UDP's.
    packets: [PacketSlot<UDP_BUF>; PACKETS],
    /// The UDP socket every frame is captured to, and the interface it's of, or all of them.
    capture: Option<(UdpHandle, Option<u8>)>,
    /// Path MTUs learned, each to a destination, until a time.
    /// `PMTUS` of them: Zephyr's `NET_IPV4_PMTU_DESTINATION_CACHE_ENTRIES` and IPv6's together.
    pmtu: [Option<(IpAddr, u16, u64)>; PMTUS],
    stats: Stats,
    secret: [u64; 2],
    /// How many random numbers have been had from the secret.
    drawn: u64,
    ip_id: u16,
    ipv6_fragment_id: u32,
    next_port: u16,
    ping_id: u16,
    tcp_turn: usize,
    icmp_errors_left: u32,
    second: u64,
    _features: PhantomData<F>,
}

/// What the loopback queue's entries say they're from: nothing looks at it.
const LOOP_META: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);

/// SipHash-2-4, as RFC 6528 wants initial sequence numbers no outsider can work out.
fn siphash(key: [u64; 2], words: &[u64]) -> u64 {
    let mut v = [
        key[0] ^ 0x736f_6d65_7073_6575,
        key[1] ^ 0x646f_7261_6e64_6f6d,
        key[0] ^ 0x6c79_6765_6e65_7261,
        key[1] ^ 0x7465_6462_7974_6573,
    ];
    fn round(v: &mut [u64; 4]) {
        v[0] = v[0].wrapping_add(v[1]);
        v[1] = v[1].rotate_left(13) ^ v[0];
        v[0] = v[0].rotate_left(32);
        v[2] = v[2].wrapping_add(v[3]);
        v[3] = v[3].rotate_left(16) ^ v[2];
        v[0] = v[0].wrapping_add(v[3]);
        v[3] = v[3].rotate_left(21) ^ v[0];
        v[2] = v[2].wrapping_add(v[1]);
        v[1] = v[1].rotate_left(17) ^ v[2];
        v[2] = v[2].rotate_left(32);
    }
    for &word in words {
        v[3] ^= word;
        round(&mut v);
        round(&mut v);
        v[0] ^= word;
    }
    let last = (words.len() as u64 * 8) << 56;
    v[3] ^= last;
    round(&mut v);
    round(&mut v);
    v[0] ^= last;
    v[2] ^= 0xff;
    for _ in 0..4 {
        round(&mut v);
    }
    v[0] ^ v[1] ^ v[2] ^ v[3]
}

fn address_words(address: IpAddr) -> [u64; 2] {
    let value = match address {
        IpAddr::V4(ip) => u128::from(u32::from(ip)),
        IpAddr::V6(ip) => u128::from(ip),
    };
    [(value >> 64) as u64, value as u64]
}

fn ndp_option_mac(mut options: &[u8], wanted: u8) -> Option<[u8; 6]> {
    while let [kind, units, ..] = *options {
        let length = usize::from(units) * 8;
        let option = options.get(..length).filter(|_| length > 0)?;
        if kind == wanted && length == 8 {
            return option.get(2..8)?.try_into().ok();
        }
        options = &options[length..];
    }
    None
}

impl<
    F: Features,
    const IFACES: usize,
    const TCPS: usize,
    const TCP_TX: usize,
    const TCP_RX: usize,
    const UDPS: usize,
    const UDP_BUF: usize,
    const NEIGHBOURS: usize,
    const FRAG_SLOTS: usize,
    const FRAG_SIZE: usize,
    const LOOP_BYTES: usize,
    const GROUPS: usize,
    const ROUTES: usize,
    const FLOWS: usize,
    const FDB: usize,
    const PACKETS: usize,
    const PMTUS: usize,
>
    Stack<
        F,
        IFACES,
        TCPS,
        TCP_TX,
        TCP_RX,
        UDPS,
        UDP_BUF,
        NEIGHBOURS,
        FRAG_SLOTS,
        FRAG_SIZE,
        LOOP_BYTES,
        GROUPS,
        ROUTES,
        FLOWS,
        FDB,
        PACKETS,
        PMTUS,
    >
{
    /// What `tx` in [`Buffers`] has to be able to take: the largest thing that could be sent.
    pub const TX_BUFFER: usize = HEADROOM + {
        let largest = if UDP_BUF > FRAG_SIZE { UDP_BUF } else { FRAG_SIZE };
        if largest > ETHERNET_MTU { largest } else { ETHERNET_MTU }
    };

    /// A stack with nothing in it. [`Stack::set_secret`] has to be called for its numbers to be any use.
    pub const fn new() -> Self {
        Self {
            ifaces: [Interface::new(); IFACES],
            tcp: [TcpSlot {
                open: false,
                parent: None,
                backlog: 0,
                local_ip: None,
                port: 0,
                remote: None,
                tcb: Tcb::new(),
            }; TCPS],
            udp: [UdpSlot {
                open: false,
                draining: false,
                local_ip: None,
                port: 0,
                remote: None,
                rx: DatagramQueue::new(),
                tx: DatagramQueue::new(),
                undeliverable: false,
                multicast_ttl: MULTICAST_TTL,
                joined: [None; SOCKET_GROUPS],
            }; UDPS],
            arp: NeighbourTable::new((0, Ipv4Addr::UNSPECIFIED)),
            ndp: NeighbourTable::new((0, Ipv6Addr::UNSPECIFIED)),
            fragments: Reassembler::new(FRAGMENT_TIMEOUT_MS),
            loopback: DatagramQueue::new(),
            pings: [Ping {
                state: PingState::Free,
                target: IpAddr::V4(Ipv4Addr::UNSPECIFIED),
                id: 0,
                seq: 0,
                length: 0,
                sent_at: 0,
                rtt: 0,
            }; PINGS],
            groups: [Memberships::new(); IFACES],
            routes: Routes::new(),
            nat: Nat::new(),
            fdb: Fdb::new(),
            packets: [PacketSlot {
                open: false,
                kind: PacketKind::Raw,
                iface: None,
                protocol: 0,
                rx: DatagramQueue::new(),
                tx: DatagramQueue::new(),
            }; PACKETS],
            capture: None,
            pmtu: [None; PMTUS],
            stats: Stats::new(),
            secret: [0; 2],
            drawn: 0,
            ip_id: 1,
            ipv6_fragment_id: 1,
            next_port: EPHEMERAL_START,
            ping_id: 1,
            tcp_turn: 0,
            icmp_errors_left: ICMP_ERRORS_PER_SECOND,
            second: 0,
            _features: PhantomData,
        }
    }

    /// Sets what makes this stack's numbers hard to guess, from wherever randomness comes from.
    pub fn set_secret(&mut self, secret: [u64; 2]) {
        self.secret = secret;
        self.next_port = EPHEMERAL_START + (siphash(secret, &[1]) % u64::from(u16::MAX - EPHEMERAL_START)) as u16;
        self.ip_id = siphash(secret, &[2]) as u16;
        self.ipv6_fragment_id = siphash(secret, &[3]) as u32;
        self.ping_id = siphash(secret, &[4]) as u16;
    }

    pub fn stats(&self) -> Stats {
        self.stats
    }

    // Interfaces.

    /// Adds an interface, with its address, and says which it is. It has an IPv6 link-local address coming
    /// if that's on, and no IPv4 one until told or until DHCP gets one.
    pub fn add_interface(&mut self, mac: [u8; 6], now: u64) -> Option<usize> {
        let index = self.ifaces.iter().position(|i| !i.present)?;
        let interface = &mut self.ifaces[index];
        *interface = Interface::new();
        interface.present = true;
        interface.mac = mac;
        if F::IPV6 {
            self.add_v6_address(index, ipv6_link_local(mac), 64, u64::MAX, now);
        }
        Some(index)
    }

    /// Adds a point-to-point interface, such as PPP's, whose device sends and receives IP packets with nothing
    /// in front, and says which it is. Everything routed to it goes to the other end, so nothing is resolved.
    /// It's IPv4 only, as IPV6CP isn't here.
    pub fn add_point_to_point(&mut self) -> Option<usize> {
        let index = self.ifaces.iter().position(|i| !i.present)?;
        let interface = &mut self.ifaces[index];
        *interface = Interface::new();
        interface.present = true;
        interface.point_to_point = true;
        Some(index)
    }

    /// Adds an interface such as 6LoWPAN's, whose device sends and receives IPv6 packets with nothing in
    /// front, and works out for itself where on its link each goes, as its link-layer addresses are in its
    /// interface identifiers: so nothing is resolved here, and there's no neighbour discovery or duplicate
    /// address detection. It starts with the link-local address given. See DESIGN.md §7.50.
    pub fn add_ip_interface(&mut self, link_local: Ipv6Addr) -> Option<usize> {
        if !F::IPV6 {
            return None;
        }
        let index = self.add_point_to_point()?;
        self.add_v6_address(index, link_local, 64, u64::MAX, 0);
        Some(index)
    }

    fn iface(&self, index: usize) -> Option<&Interface> {
        self.ifaces.get(index).filter(|i| i.present)
    }

    fn iface_mut(&mut self, index: usize) -> Option<&mut Interface> {
        self.ifaces.get_mut(index).filter(|i| i.present)
    }

    /// Sets the interface's IPv4 configuration, or takes it away.
    pub fn set_ipv4(&mut self, index: usize, config: Option<Ipv4Config>) -> Result<(), SocketError> {
        if !F::IPV4 {
            return Err(SocketError::Unsupported);
        }
        let interface = self.iface_mut(index).ok_or(SocketError::BadHandle)?;
        interface.ipv4 = config;
        Ok(())
    }

    pub fn ipv4(&self, index: usize) -> Option<Ipv4Config> {
        self.iface(index)?.ipv4
    }

    /// The first thing that's known to answer DNS.
    pub fn dns_server(&self) -> Option<IpAddr> {
        let v4 = self.ifaces.iter().find_map(|i| i.ipv4.and_then(|c| c.dns));
        let v6 = self.ifaces.iter().find_map(|i| i.v6_dns);
        v4.map(IpAddr::V4).or(v6.map(IpAddr::V6))
    }

    /// Adds an IPv6 address, which has to pass duplicate address detection before use if that's on.
    pub fn add_ipv6(&mut self, index: usize, address: Ipv6Addr, prefix: u8, now: u64) -> Result<(), SocketError> {
        if !F::IPV6 {
            return Err(SocketError::Unsupported);
        }
        self.iface(index).ok_or(SocketError::BadHandle)?;
        if self.add_v6_address(index, address, prefix, u64::MAX, now) {
            Ok(())
        } else {
            Err(SocketError::NoSockets)
        }
    }

    fn add_v6_address(&mut self, index: usize, address: Ipv6Addr, prefix: u8, valid_until: u64, now: u64) -> bool {
        let Some(interface) = self.iface_mut(index) else {
            return false;
        };
        if let Some(slot) = interface.v6_slot(address) {
            interface.v6[slot].valid_until = valid_until;
            return true;
        }
        let Some(slot) = interface.v6.iter().position(|a| a.state == V6State::Free) else {
            return false;
        };
        // An interface with no neighbour discovery has no duplicate address detection either.
        let detect = F::IPV6_DAD && !interface.point_to_point;
        interface.v6[slot] = V6Address {
            address,
            prefix,
            state: if detect {
                V6State::Tentative {
                    until: now + DAD_WAIT_MS,
                    asked: false,
                }
            } else {
                V6State::Preferred
            },
            valid_until,
        };
        true
    }

    /// The first usable global IPv6 address the interface has, or else its link-local one.
    pub fn ipv6(&self, index: usize) -> Option<Ipv6Addr> {
        let interface = self.iface(index)?;
        interface.global_v6().or(interface.link_local())
    }

    /// Whether the interface has this address, ready for use.
    pub fn has_ipv6(&self, index: usize, address: Ipv6Addr) -> bool {
        self.iface(index).is_some_and(|i| i.has_v6(address))
    }

    /// Whether this address has turned out to be someone else's.
    pub fn ipv6_is_duplicate(&self, index: usize, address: Ipv6Addr) -> bool {
        self.iface(index).is_some_and(|i| {
            i.v6.iter()
                .any(|a| a.address == address && a.state == V6State::Duplicate)
        })
    }

    /// The router being used, if any.
    pub fn ipv6_router(&self, index: usize) -> Option<Ipv6Addr> {
        self.iface(index)?
            .routers
            .iter()
            .flatten()
            .next()
            .map(|router| router.address)
    }

    /// What's known of where an address on this link is.
    pub fn neighbour_v4(&self, index: usize, address: Ipv4Addr) -> Option<[u8; 6]> {
        self.arp.peek((index as u8, address))
    }

    pub fn neighbour_v6(&self, index: usize, address: Ipv6Addr) -> Option<[u8; 6]> {
        self.ndp.peek((index as u8, address))
    }

    /// Starts DHCP on an interface, with `xid` to start from. Whatever IPv4 address it had goes.
    pub fn start_dhcp(&mut self, index: usize, xid: u32, now: u64) -> Result<(), SocketError> {
        if !(F::DHCPV4 && F::IPV4 && F::UDP) {
            return Err(SocketError::Unsupported);
        }
        let interface = self.iface_mut(index).ok_or(SocketError::BadHandle)?;
        interface.ipv4 = None;
        interface.dhcp = Some(dhcpv4::Client::new(interface.mac, xid, now));
        Ok(())
    }

    /// Starts DHCPv6 on an interface, asking for what's `wanted`, with `xid` and `random` to start from.
    pub fn start_dhcpv6(
        &mut self,
        index: usize,
        wanted: dhcpv6::Wanted,
        xid: u32,
        random: u64,
        now: u64,
    ) -> Result<(), SocketError> {
        if !(F::DHCPV6 && F::IPV6 && F::UDP) {
            return Err(SocketError::Unsupported);
        }
        let interface = self.iface_mut(index).ok_or(SocketError::BadHandle)?;
        if interface.point_to_point {
            return Err(SocketError::Unsupported);
        }
        interface.dhcp6 = Some(dhcpv6::Client::new(interface.mac, wanted, xid, random, now));
        Ok(())
    }

    /// The DHCPv6 client's state, if it's running.
    pub fn dhcpv6_state(&self, index: usize) -> Option<dhcpv6::State> {
        Some(self.iface(index)?.dhcp6?.state())
    }

    /// What DHCPv6 has given, if it's running.
    pub fn dhcpv6_lease(&self, index: usize) -> Option<dhcpv6::Lease> {
        Some(self.iface(index)?.dhcp6?.lease())
    }

    /// Each IPv6 address an interface has ready for use, into `out`, and how many.
    pub fn ipv6_addresses(&self, index: usize, out: &mut [Ipv6Addr]) -> usize {
        let Some(interface) = self.iface(index) else {
            return 0;
        };
        let ready = interface.v6.iter().filter(|a| a.state == V6State::Preferred);
        let mut count = 0;
        for (slot, address) in out.iter_mut().zip(ready) {
            *slot = address.address;
            count += 1;
        }
        count
    }

    /// The DHCP client's state, if it's running.
    pub fn dhcp_state(&self, index: usize) -> Option<dhcpv4::State> {
        Some(self.iface(index)?.dhcp?.state())
    }

    /// Adds a virtual LAN's interface on the device of interface `parent`, as `net_eth_vlan_enable` does, and
    /// says which it is. It has the device's Ethernet address and its own IP addresses, sockets and
    /// neighbours. Frames with its tag are its, and what it sends is tagged; untagged frames stay the parent's,
    /// and tagged ones for a VLAN with no interface here are dropped. Its MTU is 1496, as the drivers here take
    /// frames of 1514 bytes at most, tag and all.
    pub fn add_vlan(&mut self, parent: usize, vid: u16, now: u64) -> Result<usize, SocketError> {
        if !F::VLAN {
            return Err(SocketError::Unsupported);
        }
        let interface = self.iface(parent).ok_or(SocketError::BadHandle)?;
        // Not on a VLAN, a bridge or a bridge's port, which have no device of their own.
        if interface.point_to_point || interface.role.is_some() || !(1..=4094).contains(&vid) {
            return Err(SocketError::Unsupported);
        }
        let mac = interface.mac;
        if self
            .ifaces
            .iter()
            .any(|i| i.present && i.vlan() == Some((parent as u8, vid)))
        {
            return Err(SocketError::AddressInUse);
        }
        let index = self.add_interface(mac, now).ok_or(SocketError::NoSockets)?;
        self.ifaces[index].role = Some(Role::Vlan(parent as u8, vid));
        self.ifaces[index].mtu = (ETHERNET_MTU - VLAN_TAG) as u16;
        Ok(index)
    }

    /// An interface's Ethernet address.
    pub fn mac(&self, index: usize) -> Option<[u8; 6]> {
        Some(self.iface(index)?.mac)
    }

    /// The VLAN an interface is on, if it's a VLAN's.
    pub fn vlan(&self, index: usize) -> Option<u16> {
        self.iface(index)?.vlan().map(|(_, vid)| vid)
    }

    /// Whether an interface has VLANs on its device, whose groups its device's filter has to let in too.
    pub fn has_vlans(&self, index: usize) -> bool {
        self.ifaces
            .iter()
            .any(|i| i.present && i.vlan().is_some_and(|(parent, _)| usize::from(parent) == index))
    }

    /// Adds an Ethernet bridge, as Zephyr's bridge interface: an interface of its own, with `mac`, that has
    /// addresses and sockets as any has, and whose frames go out of its ports. See [`Stack::bridge_add_port`].
    pub fn add_bridge(&mut self, mac: [u8; 6], now: u64) -> Result<usize, SocketError> {
        if !F::BRIDGE {
            return Err(SocketError::Unsupported);
        }
        let index = self.add_interface(mac, now).ok_or(SocketError::NoSockets)?;
        self.ifaces[index].role = Some(Role::Bridge);
        Ok(index)
    }

    /// Makes an interface a port of a bridge, as `eth_bridge_iface_add` does. What it takes in, whoever it's
    /// to, is the bridge's: its source is learned as being on this port, and it goes on out of the port its
    /// destination was last heard on, or all of them but this one if it's a group's or nobody's yet; and up to
    /// the bridge, if it's to the bridge's address or a group. The port's own addresses, routes and groups go:
    /// it has none. A VLAN, a bridge or a port already can't be one.
    pub fn bridge_add_port(&mut self, bridge: usize, port: usize) -> Result<(), SocketError> {
        if !F::BRIDGE {
            return Err(SocketError::Unsupported);
        }
        if !self.iface(bridge).is_some_and(|i| i.is_bridge()) {
            return Err(SocketError::BadHandle);
        }
        let interface = self.iface_mut(port).ok_or(SocketError::BadHandle)?;
        if interface.role.is_some() || interface.point_to_point {
            return Err(SocketError::Unsupported);
        }
        let mac = interface.mac;
        *interface = Interface::new();
        interface.present = true;
        interface.mac = mac;
        interface.role = Some(Role::PortOf(bridge as u8));
        self.arp.retain(|(i, _)| usize::from(i) != port);
        self.ndp.retain(|(i, _)| usize::from(i) != port);
        // Nor routes by it, nor groups it was in.
        self.routes.forget(port as u8);
        self.groups[port] = Memberships::new();
        Ok(())
    }

    /// Whether an interface is a bridge's port, which takes in every frame, whoever it's for.
    pub fn is_bridge_port(&self, index: usize) -> bool {
        self.iface(index).is_some_and(|i| i.port_of().is_some())
    }

    /// How many addresses the bridge knows the port of.
    pub fn bridge_known(&self, now: u64) -> usize {
        self.fdb.len(now)
    }

    // Routing.

    /// Sets the most an IP packet sent on an interface can be, as `net_if_set_mtu` does: from IPv6's least of
    /// 1280 (IPv4's 576 with no IPv6, and 68 on a link that IPv6 has nothing to do with, such as PPP's) to
    /// Ethernet's 1500. What's bigger is sent in pieces, or, forwarded, refused with an ICMP error that says this.
    pub fn set_mtu(&mut self, index: usize, mtu: u16) -> Result<(), SocketError> {
        let interface = self.iface_mut(index).ok_or(SocketError::BadHandle)?;
        let least = match (interface.is_ipv4_only(), F::IPV6) {
            (true, _) => LINK_LEAST_V4,
            (false, true) => PMTU_LEAST_V6,
            (false, false) => PMTU_LEAST_V4,
        };
        let most = if interface.vlan().is_some() {
            ETHERNET_MTU - VLAN_TAG
        } else {
            ETHERNET_MTU
        };
        if !(least..=most as u16).contains(&mtu) {
            return Err(SocketError::Unsupported);
        }
        interface.mtu = mtu;
        Ok(())
    }

    /// The interface's MTU.
    pub fn mtu(&self, index: usize) -> Option<u16> {
        Some(self.iface(index)?.mtu)
    }

    /// Adds a route to `destination`/`prefix` by an interface, through `gateway` or straight to it, as
    /// `net_route_add` and `net_route_ipv4_add` do; or changes the one to that prefix. The longest prefix that
    /// covers an address is the one taken, after the interfaces' own networks.
    pub fn add_route(
        &mut self,
        destination: IpAddr,
        prefix: u8,
        index: usize,
        gateway: Option<IpAddr>,
    ) -> Result<(), SocketError> {
        let on = match destination {
            IpAddr::V4(_) => F::IPV4 && F::IPV4_ROUTE,
            IpAddr::V6(_) => F::IPV6 && F::IPV6_ROUTE,
        };
        if !on || ROUTES == 0 {
            return Err(SocketError::Unsupported);
        }
        self.iface(index).ok_or(SocketError::BadHandle)?;
        self.routes
            .add(forward::Route {
                destination,
                prefix,
                iface: index as u8,
                gateway,
            })
            .map_err(|error| match error {
                forward::RouteError::Full => SocketError::NoSockets,
                forward::RouteError::Invalid => SocketError::Unsupported,
            })
    }

    /// Every route there is, as `net_route_foreach` goes through them.
    pub fn routes(&self) -> impl Iterator<Item = forward::Route> + '_ {
        self.routes.iter().copied()
    }

    /// Takes away the route to a prefix, and says whether there was one.
    pub fn remove_route(&mut self, destination: IpAddr, prefix: u8) -> bool {
        self.routes.remove(destination, prefix)
    }

    /// Masquerades what's forwarded out of an interface as its own, by its IPv4 address and ports of its
    /// own, as Linux's `MASQUERADE` and a Zephyr `iptables` rule with an output interface do. Only answers
    /// come back in.
    pub fn set_masquerade(&mut self, index: usize, on: bool) -> Result<(), SocketError> {
        if !(F::IPV4 && F::IPV4_FORWARDING && F::IPV4_NAT) || FLOWS == 0 {
            return Err(SocketError::Unsupported);
        }
        self.iface_mut(index).ok_or(SocketError::BadHandle)?.masquerade = on;
        Ok(())
    }

    /// How many flows the NAT has going.
    pub fn nat_flows(&self, now: u64) -> usize {
        self.nat.flows(now)
    }

    // Multicast groups.

    fn membership_settings() -> mcast::Settings {
        mcast::Settings {
            igmp: F::IGMP && F::IPV4,
            igmp_v3: F::IGMPV3,
            igmp_robustness: F::IGMP_ROBUSTNESS,
            mld: F::MLD && F::IPV6,
            mld_v1: F::MLD_V1_COMPAT,
            mld_robustness: F::MLD_ROBUSTNESS,
        }
    }

    /// How many times a change of this interface's membership of this group is told: none, if nothing's to
    /// hear it.
    fn robustness(&self, index: usize, group: IpAddr) -> u8 {
        let settings = Self::membership_settings();
        match group {
            _ if self.ifaces[index].point_to_point => 0,
            IpAddr::V4(_) if settings.igmp => settings.igmp_robustness,
            IpAddr::V6(_) if settings.mld => settings.mld_robustness,
            _ => 0,
        }
    }

    /// A number nobody outside can guess, for the delays IGMP and MLD pick.
    fn random(&mut self) -> u64 {
        self.drawn = self.drawn.wrapping_add(1);
        siphash(self.secret, &[5, self.drawn])
    }

    /// Joins a group on an interface, as `net_if_ipv4_maddr_add` and `net_if_ipv6_maddr_add` with `net_ipv4_igmp_join`
    /// and `net_ipv6_mld_join` do: it's heard from now on, and reported if IGMP or MLD is on. Each join wants a
    /// leave: they're counted.
    pub fn join(&mut self, index: usize, group: IpAddr, now: u64) -> Result<(), SocketError> {
        if !Self::supports(group) {
            return Err(SocketError::Unsupported);
        }
        self.iface(index).ok_or(SocketError::BadHandle)?;
        let robustness = self.robustness(index, group);
        self.groups[index]
            .join(group, now, robustness)
            .map(|_| ())
            .map_err(group_error)
    }

    /// Leaves a group it joined, once each join has been.
    pub fn leave(&mut self, index: usize, group: IpAddr, now: u64) -> Result<(), SocketError> {
        self.iface(index).ok_or(SocketError::BadHandle)?;
        let robustness = self.robustness(index, group);
        self.groups[index]
            .leave(group, now, robustness)
            .map(|_| ())
            .map_err(group_error)
    }

    /// Whether frames to a group are taken on an interface: those it's joined and those every host is in.
    pub fn hears_group(&self, index: usize, group: IpAddr) -> bool {
        let Some(interface) = self.iface(index) else {
            return false;
        };
        match group {
            IpAddr::V4(group) => {
                F::IPV4 && (group == mcast::ALL_SYSTEMS || self.groups[index].hears(IpAddr::V4(group)))
            }
            IpAddr::V6(group) => {
                F::IPV6 && (interface.hears_multicast(group) || self.groups[index].hears(IpAddr::V6(group)))
            }
        }
    }

    /// The most Ethernet addresses [`Stack::multicast_macs`] can say.
    pub const MULTICAST_MACS: usize = 2 + V6_ADDRESSES + GROUPS;

    /// The Ethernet addresses of every group an interface hears, for its device's filter, in `out`, which
    /// [`Stack::MULTICAST_MACS`] are always enough for. Says how many, or none for an interface that isn't
    /// there. A point-to-point one has none.
    pub fn multicast_macs(&self, index: usize, out: &mut [[u8; 6]]) -> Option<usize> {
        let interface = self.iface(index)?;
        let mut count = 0;
        let mut add = |mac: [u8; 6]| {
            if !out[..count].contains(&mac) && count < out.len() {
                out[count] = mac;
                count += 1;
            }
        };
        if interface.point_to_point {
            return Some(0);
        }
        if F::IPV4 {
            add(ipv4_multicast_mac(mcast::ALL_SYSTEMS));
        }
        if F::IPV6 {
            add(ipv6_multicast_mac(ALL_NODES));
            for address in &interface.v6 {
                if address.state != V6State::Free && address.state != V6State::Duplicate {
                    add(ipv6_multicast_mac(solicited_node(address.address)));
                }
            }
        }
        for group in self.groups[index].heard() {
            add(match group {
                IpAddr::V4(group) => ipv4_multicast_mac(group),
                IpAddr::V6(group) => ipv6_multicast_mac(group),
            });
        }
        Some(count)
    }

    /// Whether anything is waiting that a poll would act on straight away.
    pub fn has_work(&self) -> bool {
        (F::LOOPBACK && !self.loopback.is_empty())
            || self
                .udp
                .iter()
                .any(|slot| (slot.open || slot.draining) && !slot.tx.is_empty())
            || self.tcp.iter().any(|slot| slot.open && slot.tcb.wants_to_send())
            || self.pings.iter().any(|ping| ping.state == PingState::ToSend)
    }

    /// When a poll next has to happen, if no frames come first and nothing's waiting to go out. Without
    /// a device to look at, this and being told of new work are all there is to wake up for.
    pub fn next_deadline(&self) -> Option<u64> {
        let mut soonest: Option<u64> = None;
        let mut consider = |at: Option<u64>| {
            soonest = match (soonest, at) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            };
        };
        for slot in &self.tcp {
            if slot.open {
                consider(slot.tcb.next_deadline());
            }
        }
        for (index, interface) in self.ifaces.iter().enumerate() {
            if interface.present {
                consider(interface.dhcp.map(|client| client.next_deadline()));
                consider(interface.dhcp6.map(|client| client.next_deadline()));
                consider(self.groups[index].next_deadline(&Self::membership_settings()));
                for address in &interface.v6 {
                    if let V6State::Tentative { until, .. } = address.state {
                        consider(Some(until));
                    }
                }
                if interface.rs_tries > 0
                    && interface.rs_tries < RS_TRIES
                    && interface.routers.iter().all(Option::is_none)
                {
                    consider(Some(interface.rs_next));
                }
            }
        }
        soonest
    }

    // Sockets: UDP.

    fn alloc_port(&mut self, tcp: bool) -> Option<u16> {
        let span = u32::from(u16::MAX - EPHEMERAL_START) + 1;
        for _ in 0..span {
            let port = self.next_port;
            self.next_port = if port == u16::MAX { EPHEMERAL_START } else { port + 1 };
            let taken = if tcp {
                self.tcp.iter().any(|slot| slot.open && slot.port == port)
            } else {
                self.udp.iter().any(|slot| slot.open && slot.port == port)
            };
            if !taken {
                return Some(port);
            }
        }
        None
    }

    fn supports(address: IpAddr) -> bool {
        match address {
            IpAddr::V4(_) => F::IPV4,
            IpAddr::V6(_) => F::IPV6,
        }
    }

    fn udp_slot(&mut self, handle: UdpHandle) -> Result<&mut UdpSlot<UDP_BUF>, SocketError> {
        self.udp
            .get_mut(handle.0)
            .filter(|slot| slot.open)
            .ok_or(SocketError::BadHandle)
    }

    pub fn udp_open(&mut self) -> Result<UdpHandle, SocketError> {
        if !F::UDP {
            return Err(SocketError::Unsupported);
        }
        // A socket now is worth more than what one closed has yet to send, but only when there's no other.
        let index = self
            .udp
            .iter()
            .position(|slot| !slot.open && !slot.draining)
            .or_else(|| self.udp.iter().position(|slot| !slot.open))
            .ok_or(SocketError::NoSockets)?;
        let slot = &mut self.udp[index];
        slot.open = true;
        slot.draining = false;
        slot.local_ip = None;
        slot.port = 0;
        slot.remote = None;
        slot.rx.clear();
        slot.tx.clear();
        slot.undeliverable = false;
        slot.multicast_ttl = MULTICAST_TTL;
        slot.joined = [None; SOCKET_GROUPS];
        Ok(UdpHandle(index))
    }

    /// Closes it, which leaves every group it joined.
    pub fn udp_close(&mut self, handle: UdpHandle, now: u64) -> Result<(), SocketError> {
        let joined = core::mem::take(&mut self.udp_slot(handle)?.joined);
        for (index, group) in joined.into_iter().flatten() {
            // It was joined, so leaving can't go wrong.
            let _ = self.leave(usize::from(index), group, now);
        }
        // A capture to it ends with it, or the next socket to have its slot would be sent every frame.
        if self.capture.is_some_and(|(capture, _)| capture == handle) {
            self.capture = None;
        }
        let slot = self.udp_slot(handle)?;
        slot.open = false;
        // What it was sent is nobody's now; what it sent still goes, from the port it had.
        slot.rx.clear();
        slot.draining = !slot.tx.is_empty();
        Ok(())
    }

    /// Joins a group on an interface for this socket, as `IP_ADD_MEMBERSHIP` and `IPV6_JOIN_GROUP` do: datagrams
    /// to it, on its port, come to it, and to any other socket on that port.
    pub fn udp_join(&mut self, handle: UdpHandle, index: usize, group: IpAddr, now: u64) -> Result<(), SocketError> {
        let slot = self.udp_slot(handle)?;
        let entry = (index as u8, group);
        if slot.joined.contains(&Some(entry)) {
            return Err(SocketError::AddressInUse);
        }
        let free = slot
            .joined
            .iter()
            .position(Option::is_none)
            .ok_or(SocketError::NoSockets)?;
        self.join(index, group, now)?;
        self.udp_slot(handle)?.joined[free] = Some(entry);
        Ok(())
    }

    /// Leaves a group this socket joined.
    pub fn udp_leave(&mut self, handle: UdpHandle, index: usize, group: IpAddr, now: u64) -> Result<(), SocketError> {
        let slot = self.udp_slot(handle)?;
        let at = slot
            .joined
            .iter()
            .position(|joined| *joined == Some((index as u8, group)))
            .ok_or(SocketError::InvalidState)?;
        slot.joined[at] = None;
        self.leave(index, group, now)
    }

    /// The TTL or hop limit its datagrams to groups go with: 1 unless set, so that they stay on the link.
    pub fn udp_set_multicast_ttl(&mut self, handle: UdpHandle, ttl: u8) -> Result<(), SocketError> {
        self.udp_slot(handle)?.multicast_ttl = ttl;
        Ok(())
    }

    /// Takes a local address: port 0 picks one, and an address of nothing listens on all of them.
    pub fn udp_bind(&mut self, handle: UdpHandle, local: SocketAddr) -> Result<(), SocketError> {
        if !Self::supports(local.ip()) {
            return Err(SocketError::Unsupported);
        }
        self.udp_slot(handle)?;
        let mut port = local.port();
        if port == 0 {
            port = self.alloc_port(false).ok_or(SocketError::NoSockets)?;
        } else if self
            .udp
            .iter()
            .enumerate()
            .any(|(i, s)| s.open && s.port == port && i != handle.0)
        {
            return Err(SocketError::AddressInUse);
        }
        let slot = self.udp_slot(handle)?;
        slot.port = port;
        slot.local_ip = (!local.ip().is_unspecified()).then_some(local.ip());
        Ok(())
    }

    /// Fixes where datagrams go, and whose are listened to.
    pub fn udp_connect(&mut self, handle: UdpHandle, remote: SocketAddr) -> Result<(), SocketError> {
        if !Self::supports(remote.ip()) {
            return Err(SocketError::Unsupported);
        }
        self.udp_slot(handle)?.remote = Some(remote);
        Ok(())
    }

    /// The port it has, which can have been picked for it.
    pub fn udp_local_port(&mut self, handle: UdpHandle) -> Result<u16, SocketError> {
        Ok(self.udp_slot(handle)?.port)
    }

    /// Queues a datagram. `None` means to whoever it's connected to.
    pub fn udp_send(&mut self, handle: UdpHandle, to: Option<SocketAddr>, data: &[u8]) -> Result<(), SocketError> {
        if self.udp_slot(handle)?.port == 0 {
            let port = self.alloc_port(false).ok_or(SocketError::NoSockets)?;
            self.udp_slot(handle)?.port = port;
        }
        let slot = self.udp_slot(handle)?;
        let target = to.or(slot.remote).ok_or(SocketError::NotConnected)?;
        if data.len() > DatagramQueue::<UDP_BUF>::MAX_DATAGRAM {
            return Err(SocketError::TooLong);
        }
        if !Self::supports(target.ip()) {
            return Err(SocketError::Unsupported);
        }
        let slot = self.udp_slot(handle)?;
        if !slot.tx.has_room(data.len()) {
            return Err(SocketError::WouldBlock);
        }
        if core::mem::take(&mut slot.undeliverable) {
            return Err(SocketError::TimedOut);
        }
        slot.tx.push(target, data);
        Ok(())
    }

    /// Takes a datagram, as much of it as `out` holds, and says how much that was and who it's from.
    pub fn udp_recv(&mut self, handle: UdpHandle, out: &mut [u8]) -> Result<(usize, SocketAddr), SocketError> {
        let slot = self.udp_slot(handle)?;
        let (from, length) = slot.rx.pop(out).ok_or(SocketError::WouldBlock)?;
        Ok((length.min(out.len()), from))
    }

    pub fn udp_readiness(&self, handle: UdpHandle) -> Readiness {
        match self.udp.get(handle.0).filter(|slot| slot.open) {
            Some(slot) => Readiness {
                readable: !slot.rx.is_empty(),
                writable: slot.tx.has_room(DatagramQueue::<UDP_BUF>::MAX_DATAGRAM / 2),
                failed: slot.undeliverable,
            },
            None => Readiness {
                readable: true,
                writable: true,
                failed: true,
            },
        }
    }

    /// Whether everything it's been given has gone.
    pub fn udp_sent_all(&self, handle: UdpHandle) -> bool {
        self.udp.get(handle.0).is_none_or(|slot| slot.tx.is_empty())
    }

    // Sockets: TCP.

    fn tcp_slot(&mut self, handle: TcpHandle) -> Result<&mut TcpSlot<TCP_TX, TCP_RX>, SocketError> {
        self.tcp
            .get_mut(handle.0)
            .filter(|slot| slot.open && !slot.tcb.is_orphan())
            .ok_or(SocketError::BadHandle)
    }

    /// A socket to use. With none free, one that's only sitting out TIME-WAIT with nobody holding it will
    /// do, as a new connection now is worth more than a very unlikely old segment later.
    fn free_tcp(&self) -> Option<usize> {
        self.tcp.iter().position(|slot| !slot.open).or_else(|| {
            self.tcp
                .iter()
                .position(|slot| slot.tcb.is_orphan() && slot.tcb.state() == TcpState::TimeWait)
        })
    }

    pub fn tcp_open(&mut self) -> Result<TcpHandle, SocketError> {
        if !F::TCP {
            return Err(SocketError::Unsupported);
        }
        let index = self.free_tcp().ok_or(SocketError::NoSockets)?;
        let slot = &mut self.tcp[index];
        slot.open = true;
        slot.parent = None;
        slot.backlog = 0;
        slot.local_ip = None;
        slot.port = 0;
        slot.remote = None;
        slot.tcb.reset();
        Ok(TcpHandle(index))
    }

    /// Lets go of a socket. A connection carries on until it's finished sending what it had, in its own
    /// time. Whatever's left of it, including its port, is the stack's to clean up.
    pub fn tcp_close(&mut self, handle: TcpHandle, now: u64) -> Result<(), SocketError> {
        self.tcp_slot(handle)?.tcb.close(now);
        // Those nobody will now ever accept go too.
        for (index, child) in self.tcp.iter_mut().enumerate() {
            if child.open && child.parent == Some(handle.0) && index != handle.0 {
                child.parent = None;
                child.tcb.close(now);
                child.tcb.abort();
            }
        }
        Ok(())
    }

    pub fn tcp_bind(&mut self, handle: TcpHandle, local: SocketAddr) -> Result<(), SocketError> {
        if !Self::supports(local.ip()) {
            return Err(SocketError::Unsupported);
        }
        self.tcp_slot(handle)?;
        let mut port = local.port();
        if port == 0 {
            port = self.alloc_port(true).ok_or(SocketError::NoSockets)?;
        } else if self
            .tcp
            .iter()
            .enumerate()
            .any(|(i, s)| s.open && s.port == port && i != handle.0 && s.tcb.state() == TcpState::Listen)
        {
            return Err(SocketError::AddressInUse);
        }
        let slot = self.tcp_slot(handle)?;
        if slot.tcb.state() != TcpState::Closed {
            return Err(SocketError::InvalidState);
        }
        slot.port = port;
        slot.local_ip = (!local.ip().is_unspecified()).then_some(local.ip());
        Ok(())
    }

    pub fn tcp_listen(&mut self, handle: TcpHandle, backlog: usize) -> Result<(), SocketError> {
        let slot = self.tcp_slot(handle)?;
        if slot.port == 0 || slot.tcb.state() != TcpState::Closed {
            return Err(SocketError::InvalidState);
        }
        slot.backlog = backlog.max(1);
        slot.tcb.listen();
        Ok(())
    }

    /// Takes the next connection a listener has for someone, if there is one.
    pub fn tcp_accept(&mut self, handle: TcpHandle) -> Result<TcpHandle, SocketError> {
        if self.tcp_slot(handle)?.tcb.state() != TcpState::Listen {
            return Err(SocketError::InvalidState);
        }
        let index = self
            .tcp
            .iter()
            .position(|slot| {
                slot.open && slot.parent == Some(handle.0) && !slot.tcb.is_connecting() && !slot.tcb.is_orphan()
            })
            .ok_or(SocketError::WouldBlock)?;
        self.tcp[index].parent = None;
        Ok(TcpHandle(index))
    }

    /// Starts connecting: [`Stack::tcp_readiness`] says when that's done.
    pub fn tcp_connect(&mut self, handle: TcpHandle, remote: SocketAddr) -> Result<(), SocketError> {
        if !Self::supports(remote.ip()) {
            return Err(SocketError::Unsupported);
        }
        if remote.port() == 0 || remote.ip().is_unspecified() || remote.ip().is_multicast() {
            return Err(SocketError::NoRoute);
        }
        if let IpAddr::V4(ip) = remote.ip()
            && ip.is_broadcast()
        {
            return Err(SocketError::NoRoute);
        }
        let bound = {
            let slot = self.tcp_slot(handle)?;
            if slot.tcb.state() != TcpState::Closed || slot.remote.is_some() {
                return Err(SocketError::InvalidState);
            }
            slot.local_ip
        };
        let src = self.source_for(remote.ip(), bound).ok_or(SocketError::NoRoute)?;
        if self.tcp_slot(handle)?.port == 0 {
            let port = self.alloc_port(true).ok_or(SocketError::NoSockets)?;
            self.tcp_slot(handle)?.port = port;
        }
        let port = self.tcp_slot(handle)?.port;
        let iss = self.initial_sequence(src, port, remote.ip(), remote.port());
        let mss = self.our_mss(remote.ip());
        let slot = self.tcp_slot(handle)?;
        slot.local_ip = Some(src);
        slot.remote = Some(remote);
        slot.tcb.connect(iss, mss);
        Ok(())
    }

    /// The most a segment to `remote` can carry: what's left of the MTU of the interface it goes by, or of
    /// the path's if that's known and less, after the headers.
    fn our_mss(&self, remote: IpAddr) -> u16 {
        let headers = if remote.is_ipv4() { IPV4_HEADER } else { IPV6_HEADER };
        let link = self
            .route_iface(remote)
            .map_or(ETHERNET_MTU, |(iface, _)| usize::from(self.ifaces[iface].mtu));
        let now = self.second.saturating_mul(1000);
        let mtu = self
            .path_mtu(remote, now)
            .map_or(link, |path| link.min(usize::from(path)));
        (mtu - headers - TCP_HEADER) as u16
    }

    fn initial_sequence(&self, src: IpAddr, src_port: u16, dst: IpAddr, dst_port: u16) -> u32 {
        let [a, b] = address_words(src);
        let [c, d] = address_words(dst);
        let ports = (u64::from(src_port) << 16) | u64::from(dst_port);
        // RFC 6528: a hash of who's talking, and a clock so that the next connection between them moves on.
        let clock = self.second.wrapping_mul(250_000);
        (siphash(self.secret, &[a, b, c, d, ports]) as u32).wrapping_add(clock as u32)
    }

    pub fn tcp_send(&mut self, handle: TcpHandle, data: &[u8]) -> Result<usize, SocketError> {
        Ok(self.tcp_slot(handle)?.tcb.send(data)?)
    }

    pub fn tcp_recv(&mut self, handle: TcpHandle, out: &mut [u8]) -> Result<usize, SocketError> {
        Ok(self.tcp_slot(handle)?.tcb.recv(out)?)
    }

    /// Says this end has nothing more to send.
    pub fn tcp_shutdown(&mut self, handle: TcpHandle) -> Result<(), SocketError> {
        self.tcp_slot(handle)?.tcb.shutdown();
        Ok(())
    }

    /// Ends it now, with a reset if it's a connection.
    pub fn tcp_abort(&mut self, handle: TcpHandle, now: u64) -> Result<(), SocketError> {
        let slot = self.tcp_slot(handle)?;
        slot.tcb.close(now);
        slot.tcb.abort();
        Ok(())
    }

    pub fn tcp_set_nodelay(&mut self, handle: TcpHandle, nodelay: bool) -> Result<(), SocketError> {
        self.tcp_slot(handle)?.tcb.set_nodelay(nodelay);
        Ok(())
    }

    pub fn tcp_state(&self, handle: TcpHandle) -> Option<TcpState> {
        self.tcp
            .get(handle.0)
            .filter(|slot| slot.open)
            .map(|slot| slot.tcb.state())
    }

    pub fn tcp_error(&self, handle: TcpHandle) -> Option<TcpError> {
        self.tcp
            .get(handle.0)
            .filter(|slot| slot.open)
            .and_then(|slot| slot.tcb.error())
    }

    pub fn tcp_local(&self, handle: TcpHandle) -> Option<(Option<IpAddr>, u16)> {
        self.tcp
            .get(handle.0)
            .filter(|slot| slot.open)
            .map(|slot| (slot.local_ip, slot.port))
    }

    pub fn tcp_remote(&self, handle: TcpHandle) -> Option<SocketAddr> {
        self.tcp
            .get(handle.0)
            .filter(|slot| slot.open)
            .and_then(|slot| slot.remote)
    }

    /// How many are in use, including those closed by whoever had them and still finishing up.
    pub fn tcp_in_use(&self) -> usize {
        self.tcp.iter().filter(|slot| slot.open).count()
    }

    pub fn tcp_readiness(&self, handle: TcpHandle) -> Readiness {
        let Some(slot) = self.tcp.get(handle.0).filter(|slot| slot.open) else {
            return Readiness {
                readable: true,
                writable: true,
                failed: true,
            };
        };
        if slot.tcb.state() == TcpState::Listen {
            let waiting = self.tcp.iter().any(|child| {
                child.open && child.parent == Some(handle.0) && !child.tcb.is_connecting() && !child.tcb.is_orphan()
            });
            return Readiness {
                readable: waiting,
                writable: false,
                failed: false,
            };
        }
        Readiness {
            readable: slot.tcb.readable(),
            writable: slot.tcb.writable(),
            failed: slot.tcb.error().is_some(),
        }
    }

    // Echo: what `ping` uses.

    /// Starts a ping of a host. `length` bytes of a pattern go with it, and have to come back.
    pub fn ping_start(&mut self, target: IpAddr, length: usize) -> Result<PingHandle, SocketError> {
        if !Self::supports(target) {
            return Err(SocketError::Unsupported);
        }
        if ICMP_HEADER + length > ETHERNET_MTU - IPV6_HEADER {
            return Err(SocketError::TooLong);
        }
        let index = self
            .pings
            .iter()
            .position(|ping| ping.state == PingState::Free)
            .ok_or(SocketError::NoSockets)?;
        self.ping_id = self.ping_id.wrapping_add(1);
        self.pings[index] = Ping {
            state: PingState::ToSend,
            target,
            id: self.ping_id,
            seq: self.ping_id.wrapping_mul(3),
            length,
            sent_at: 0,
            rtt: 0,
        };
        Ok(PingHandle(index))
    }

    /// The round trip in milliseconds if it's come back, which frees it.
    pub fn ping_result(&mut self, handle: PingHandle) -> Option<u64> {
        let ping = self.pings.get_mut(handle.0)?;
        if ping.state != PingState::Replied {
            return None;
        }
        ping.state = PingState::Free;
        Some(ping.rtt)
    }

    pub fn ping_cancel(&mut self, handle: PingHandle) {
        if let Some(ping) = self.pings.get_mut(handle.0) {
            ping.state = PingState::Free;
        }
    }

    fn ping_pattern(id: u16, offset: usize) -> u8 {
        (offset as u8).wrapping_mul(31) ^ (id as u8)
    }

    // Path MTU.

    /// The path MTU known to `destination`, if one's been learned and hasn't expired.
    pub fn path_mtu(&self, destination: IpAddr, now: u64) -> Option<u16> {
        self.pmtu
            .iter()
            .flatten()
            .find(|(to, _, until)| *to == destination && *until > now)
            .map(|(_, mtu, _)| *mtu)
    }

    /// Takes in an ICMP error that says how big a packet can be on the way to somewhere: `quoted` is the start
    /// of the packet it's about, which has to be one of this host's, and `mtu` what it says. Only ever lowers
    /// what's known, and never below the least of each version; and lowers what each TCP connection there
    /// sends.
    fn learn_path_mtu(&mut self, quoted: &[u8], mtu: u32, now: u64) {
        if PMTUS == 0 {
            return;
        }
        let (source, destination, least, headers, protocol, transport) = match quoted.first().map(|byte| byte >> 4) {
            Some(4) if F::IPV4_PMTU && quoted.len() >= IPV4_HEADER => {
                let source = Ipv4Addr::new(quoted[12], quoted[13], quoted[14], quoted[15]);
                if !self.is_ours_v4(source) {
                    return;
                }
                let to = Ipv4Addr::new(quoted[16], quoted[17], quoted[18], quoted[19]);
                let transport = usize::from(quoted[0] & 0xf) * 4;
                let header = (IPV4_HEADER + TCP_HEADER, quoted[9], transport);
                (
                    IpAddr::V4(source),
                    IpAddr::V4(to),
                    PMTU_LEAST_V4,
                    header.0,
                    header.1,
                    header.2,
                )
            }
            Some(6) if F::IPV6_PMTU && quoted.len() >= IPV6_HEADER => {
                let address = |at: usize| {
                    let mut octets = [0; 16];
                    octets.copy_from_slice(&quoted[at..at + 16]);
                    Ipv6Addr::from(octets)
                };
                if !self.is_ours_v6(address(8)) {
                    return;
                }
                let (source, to) = (IpAddr::V6(address(8)), IpAddr::V6(address(24)));
                (
                    source,
                    to,
                    PMTU_LEAST_V6,
                    IPV6_HEADER + TCP_HEADER,
                    quoted[6],
                    IPV6_HEADER,
                )
            }
            _ => return,
        };
        // About TCP, it has to be about a segment of one of this host's connections that's still in flight, as
        // Linux has it, or anyone who can guess an address could have it send small segments.
        let mut connection = None;
        if protocol == PROTO_TCP {
            let Some(tcp) = quoted.get(transport..transport + 8) else {
                return;
            };
            let src_port = u16::from_be_bytes([tcp[0], tcp[1]]);
            let remote = SocketAddr::new(destination, u16::from_be_bytes([tcp[2], tcp[3]]));
            let seq = u32::from_be_bytes([tcp[4], tcp[5], tcp[6], tcp[7]]);
            connection = self.tcp.iter().position(|slot| {
                slot.open
                    && slot.port == src_port
                    && slot.remote == Some(remote)
                    && slot.local_ip == Some(source)
                    && slot.tcb.has_in_flight(seq)
            });
            if connection.is_none() {
                return;
            }
        }
        let Some((iface, _)) = self.route_iface(destination) else {
            return;
        };
        let current = self.path_mtu(destination, now).unwrap_or(self.ifaces[iface].mtu);
        let mtu = u16::try_from(mtu).unwrap_or(u16::MAX).max(least);
        if mtu >= current {
            // The cache knew already, but a connection may not have: one begun before it did.
            if let Some(index) = connection {
                self.tcp[index].tcb.path_mtu_lowered(current - headers as u16);
            }
            return;
        }
        let until = now + PMTU_LIFETIME_MS;
        let slot = self
            .pmtu
            .iter()
            .position(|entry| entry.is_some_and(|(to, _, _)| to == destination))
            .or_else(|| {
                self.pmtu
                    .iter()
                    .position(|entry| entry.is_none_or(|(_, _, end)| end <= now))
            })
            .unwrap_or_else(|| {
                // Full: the one that ends soonest goes.
                (0..PMTUS)
                    .min_by_key(|&at| self.pmtu[at].map_or(0, |(_, _, end)| end))
                    .unwrap_or(0)
            });
        self.pmtu[slot] = Some((destination, mtu, until));
        if let Some(index) = connection {
            self.tcp[index].tcb.path_mtu_lowered(mtu - headers as u16);
        }
    }

    /// The interface a destination is reached by, and whether it's on its link.
    fn route_iface(&self, destination: IpAddr) -> Option<(usize, bool)> {
        match destination {
            IpAddr::V4(to) => self.next_hop_v4(to).map(|(iface, _, hop)| (iface, hop == to)),
            IpAddr::V6(to) => self.next_hop_v6(to).map(|(iface, hop)| (iface, hop == to)),
        }
    }

    // Capture.

    /// Starts sending a copy of every frame an interface, or every one, takes in or sends, each in a datagram
    /// of its own, to where the UDP socket `handle` is connected: as Zephyr's `net_capture` does, with no IPIP
    /// tunnel. What the socket sends itself isn't captured. A frame for which its queue has no room is lost,
    /// and counted.
    pub fn capture_start(&mut self, handle: UdpHandle, iface: Option<usize>) -> Result<(), SocketError> {
        if !F::CAPTURE || !F::UDP {
            return Err(SocketError::Unsupported);
        }
        if self.udp_slot(handle)?.remote.is_none() {
            return Err(SocketError::NotConnected);
        }
        if let Some(index) = iface {
            self.iface(index).ok_or(SocketError::BadHandle)?;
        }
        self.capture = Some((handle, iface.map(|index| index as u8)));
        Ok(())
    }

    /// Stops capturing.
    pub fn capture_stop(&mut self) {
        self.capture = None;
    }

    fn capture(&mut self, ctx: &Ctx<'_, '_>, iface: usize, frame: &[u8]) {
        let Some((handle, of)) = self.capture else {
            return;
        };
        if ctx.capturing_capture || of.is_some_and(|of| usize::from(of) != iface) {
            return;
        }
        let Some(slot) = self.udp.get_mut(handle.0).filter(|slot| slot.open) else {
            self.capture = None;
            return;
        };
        let Some(remote) = slot.remote else {
            return;
        };
        if !slot.tx.push(remote, frame) {
            self.stats.capture_dropped = self.stats.capture_dropped.wrapping_add(1);
        }
    }

    // Sockets: packets.

    /// A packet socket of `kind` for frames of type `protocol`, or [`ETH_P_ALL`] for every one, on an interface
    /// or any: `socket(AF_PACKET, ...)` and `bind` with a `sockaddr_ll`. It sees every frame the interface's
    /// device takes in, whoever it's for, alongside the stack, which still has it too.
    pub fn packet_open(
        &mut self,
        kind: PacketKind,
        protocol: u16,
        iface: Option<usize>,
    ) -> Result<PacketHandle, SocketError> {
        if !F::PACKET || PACKETS == 0 {
            return Err(SocketError::Unsupported);
        }
        if let Some(index) = iface {
            self.iface(index).ok_or(SocketError::BadHandle)?;
        }
        let index = self
            .packets
            .iter()
            .position(|slot| !slot.open)
            .ok_or(SocketError::NoSockets)?;
        let slot = &mut self.packets[index];
        slot.open = true;
        slot.kind = kind;
        slot.protocol = protocol;
        slot.iface = iface.map(|index| index as u8);
        slot.rx.clear();
        slot.tx.clear();
        Ok(PacketHandle(index))
    }

    pub fn packet_close(&mut self, handle: PacketHandle) {
        if let Some(slot) = self.packets.get_mut(handle.0) {
            slot.open = false;
        }
    }

    fn packet_slot(&mut self, handle: PacketHandle) -> Result<&mut PacketSlot<UDP_BUF>, SocketError> {
        self.packets
            .get_mut(handle.0)
            .filter(|slot| slot.open)
            .ok_or(SocketError::BadHandle)
    }

    /// Queues a frame to go. A raw socket's is the whole frame, from the destination address on, and goes out
    /// of `to`'s interface, or the one it's bound to; a datagram socket's is what's after the header, which is
    /// written from `to`.
    pub fn packet_send(&mut self, handle: PacketHandle, to: Option<LinkAddr>, data: &[u8]) -> Result<(), SocketError> {
        let slot = self.packet_slot(handle)?;
        let iface = match (to, slot.iface) {
            (Some(to), _) => to.iface,
            (None, Some(iface)) => usize::from(iface),
            (None, None) => return Err(SocketError::NotConnected),
        };
        let header = match slot.kind {
            PacketKind::Raw => 0,
            PacketKind::Datagram => ETHERNET_HEADER,
        };
        if data.len() + header > MAX_FRAME || (slot.kind == PacketKind::Raw && data.len() < ETHERNET_HEADER) {
            return Err(SocketError::TooLong);
        }
        let to = match (slot.kind, to) {
            (PacketKind::Datagram, None) => return Err(SocketError::NotConnected),
            (_, to) => to.map_or(
                LinkAddr {
                    iface,
                    protocol: 0,
                    mac: [0; 6],
                },
                |to| LinkAddr { iface, ..to },
            ),
        };
        if data.len() > DatagramQueue::<UDP_BUF>::MAX_DATAGRAM {
            return Err(SocketError::TooLong);
        }
        if !slot.tx.push(to.encode(), data) {
            return Err(SocketError::WouldBlock);
        }
        Ok(())
    }

    /// Takes a frame that came: a raw socket's whole, a datagram socket's after its header. Says how much of
    /// it fitted, and where it's from: the interface, its type and the sender's address.
    pub fn packet_recv(&mut self, handle: PacketHandle, out: &mut [u8]) -> Result<(usize, LinkAddr), SocketError> {
        let slot = self.packet_slot(handle)?;
        let kind = slot.kind;
        let Some((address, length)) = slot.rx.peek() else {
            return Err(SocketError::WouldBlock);
        };
        let mut header = [0; ETHERNET_HEADER];
        slot.rx.peek_data(&mut header[..length.min(ETHERNET_HEADER)]);
        let mut mac = [0; 6];
        mac.copy_from_slice(&header[6..12]);
        let from = LinkAddr {
            iface: usize::from(address.port()),
            protocol: u16::from_be_bytes([header[12], header[13]]),
            mac,
        };
        let skip = match kind {
            PacketKind::Raw => 0,
            PacketKind::Datagram => length.min(ETHERNET_HEADER),
        };
        let count = (length - skip).min(out.len());
        slot.rx.peek_data_at(skip, &mut out[..count]);
        slot.rx.drop_front();
        Ok((count, from))
    }

    pub fn packet_readiness(&self, handle: PacketHandle) -> Readiness {
        match self.packets.get(handle.0).filter(|slot| slot.open) {
            Some(slot) => Readiness {
                readable: !slot.rx.is_empty(),
                writable: slot.tx.has_room(DatagramQueue::<UDP_BUF>::MAX_DATAGRAM / 2),
                failed: false,
            },
            None => Readiness {
                readable: true,
                writable: true,
                failed: true,
            },
        }
    }

    /// Gives a frame a device took in to every packet socket that wants it.
    fn input_packet(&mut self, iface: usize, frame: &[u8]) {
        let Some(ethertype) = frame.get(12..14).map(|bytes| u16::from_be_bytes([bytes[0], bytes[1]])) else {
            return;
        };
        let from = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), iface as u16);
        for slot in &mut self.packets {
            if slot.open
                && slot.iface.is_none_or(|bound| usize::from(bound) == iface)
                && (slot.protocol == ETH_P_ALL || slot.protocol == ethertype)
            {
                // Lost if there's no room, as a datagram is.
                let _ = slot.rx.push(from, frame);
            }
        }
    }

    fn flush_packets(&mut self, ctx: &mut Ctx<'_, '_>) {
        for index in 0..PACKETS {
            if !self.packets[index].open {
                continue;
            }
            while let Some((address, length)) = self.packets[index].tx.peek() {
                let to = LinkAddr::decode(address);
                if self.iface(to.iface).is_none() {
                    self.packets[index].tx.drop_front();
                    continue;
                }
                let header = match self.packets[index].kind {
                    PacketKind::Raw => 0,
                    PacketKind::Datagram => self.write_header(to.iface, &mut ctx.tx[..], to.mac, to.protocol),
                };
                let end = header + length;
                self.packets[index].tx.peek_data(&mut ctx.tx[header..end]);
                let end = end.max(MIN_FRAME);
                ctx.tx[header + length..end].fill(0);
                let tx = core::mem::take(&mut ctx.tx);
                let sent = self.send_link(ctx, to.iface, &tx[..end]);
                ctx.tx = tx;
                match sent {
                    Err(TxError::Busy) => return,
                    _ => self.packets[index].tx.drop_front(),
                }
            }
        }
    }

    // Poll.

    /// Does all there is to do. `links` has an entry per interface, by its index. Takes at most `budget`
    /// frames from each device and from loopback.
    pub fn poll(
        &mut self,
        now: u64,
        links: &mut [Option<&mut dyn Link>],
        buffers: &mut Buffers<'_>,
        budget: usize,
    ) -> PollReport {
        let mut ctx = Ctx {
            now,
            links,
            tx: &mut *buffers.tx,
            reassembly: &mut *buffers.reassembly,
            blocked: false,
            addresses_changed: false,
            to_our_mac: false,
            capturing_capture: false,
        };
        // What's only needed to about a second.
        let second = now / 1000;
        if second != self.second {
            self.second = second;
            self.icmp_errors_left = ICMP_ERRORS_PER_SECOND;
        }
        let mut report = PollReport::default();
        for index in 0..IFACES {
            let mut taken = 0;
            while taken < budget {
                if self.ifaces[index].failed || !self.ifaces[index].present {
                    break;
                }
                let Some(Some(link)) = ctx.links.get_mut(index) else {
                    break;
                };
                match link.receive(&mut *buffers.rx) {
                    Ok(Some(length)) => {
                        taken += 1;
                        self.stats.frames_in = self.stats.frames_in.wrapping_add(1);
                        let frame = &buffers.rx[..length.min(buffers.rx.len())];
                        if self.ifaces[index].point_to_point {
                            ctx.to_our_mac = true;
                            self.input_ip(&mut ctx, Some(index), frame);
                        } else {
                            self.input_frame(&mut ctx, index, frame);
                        }
                    }
                    Ok(None) => break,
                    Err(LinkError::Busy | LinkError::BadFrame) => break,
                    Err(LinkError::Failed) => self.ifaces[index].failed = true,
                }
            }
            report.received += taken;
            report.more |= taken == budget;
        }
        if F::LOOPBACK {
            for _ in 0..budget {
                let Some((_, length)) = self.loopback.peek() else {
                    break;
                };
                let rx = &mut *buffers.rx;
                let length = length.min(rx.len());
                self.loopback.peek_data(&mut rx[..length]);
                self.loopback.drop_front();
                ctx.to_our_mac = false;
                self.input_ip(&mut ctx, None, &rx[..length]);
            }
        }
        self.run_timers(&mut ctx);
        if F::UDP {
            self.flush_udp(&mut ctx);
            ctx.capturing_capture = false;
        }
        if F::PACKET {
            self.flush_packets(&mut ctx);
        }
        if F::TCP {
            self.flush_tcp(&mut ctx);
        }
        self.flush_pings(&mut ctx);
        report.more |= F::LOOPBACK && !self.loopback.is_empty();
        report.blocked = ctx.blocked;
        report.addresses_changed = ctx.addresses_changed;
        report
    }

    fn run_timers(&mut self, ctx: &mut Ctx<'_, '_>) {
        let now = ctx.now;
        if F::IPV4_FRAGMENT || F::IPV6_FRAGMENT {
            self.fragments.expire(now);
        }
        for index in 0..IFACES {
            if !self.ifaces[index].present || self.ifaces[index].port_of().is_some() {
                continue;
            }
            if F::DHCPV4 && F::IPV4 && F::UDP {
                self.poll_dhcp(ctx, index);
            }
            if F::DHCPV6 && F::IPV6 && F::UDP {
                self.poll_dhcp6(ctx, index);
            }
            if F::IPV6 && !self.ifaces[index].point_to_point {
                self.poll_ndp(ctx, index);
            }
            if !self.ifaces[index].point_to_point {
                self.poll_groups(ctx, index);
            }
        }
    }

    /// Sends what IGMP and MLD have due: reports of joins and leaves, and answers to queries.
    fn poll_groups(&mut self, ctx: &mut Ctx<'_, '_>, index: usize) {
        let settings = Self::membership_settings();
        if !settings.igmp && !settings.mld {
            return;
        }
        // The solicited-node groups of its addresses, to answer a general query with.
        let mut solicited = [Ipv6Addr::UNSPECIFIED; V6_ADDRESSES];
        let mut count = 0;
        for address in &self.ifaces[index].v6 {
            if address.state != V6State::Free && address.state != V6State::Duplicate {
                solicited[count] = solicited_node(address.address);
                count += 1;
            }
        }
        for _ in 0..MEMBERSHIP_MESSAGES_PER_POLL {
            let random = self.random();
            let Some(message) =
                self.groups[index].next(ctx.now, random, &settings, &solicited[..count], &mut ctx.tx[HEADROOM..])
            else {
                return;
            };
            // Lost if a device is busy: a report is said more than once, and a querier asks again.
            let _ = match message.dst {
                IpAddr::V4(dst) => self.send_igmp(ctx, index, dst, message.length),
                IpAddr::V6(dst) => self.send_mld(ctx, index, dst, message.length),
            };
        }
    }

    /// Sends the IGMP message at `ctx.tx[HEADROOM..]`, with the Router Alert option and a TTL of 1, from the
    /// interface's address, or from 0.0.0.0 with none, as RFC 3376 §4.2.13 allows.
    fn send_igmp(&mut self, ctx: &mut Ctx<'_, '_>, index: usize, dst: Ipv4Addr, length: usize) -> Result<(), TxError> {
        let src = self.ifaces[index]
            .ipv4
            .map_or(Ipv4Addr::UNSPECIFIED, |config| config.address);
        let header = IPV4_HEADER + mcast::IPV4_ROUTER_ALERT.len();
        let start = HEADROOM - header;
        self.ip_id = self.ip_id.wrapping_add(1);
        write_ipv4_options(
            &mut ctx.tx[start..],
            &Ipv4Write {
                src,
                dst,
                protocol: mcast::PROTO_IGMP,
                ttl: mcast::HOP_LIMIT,
                id: self.ip_id,
                dont_fragment: false,
                more_fragments: false,
                fragment_offset: 0,
                payload_len: length,
            },
            &mcast::IPV4_ROUTER_ALERT,
        );
        let next = Next::Ethernet {
            iface: index,
            mac: ipv4_multicast_mac(dst),
        };
        self.deliver(ctx, next, ETHERTYPE_IPV4, start, header + length)
    }

    /// Sends the MLD message at `ctx.tx[HEADROOM..]`, behind a hop-by-hop header with the Router Alert option,
    /// with a hop limit of 1, from the link-local address, or from :: if there's none yet: RFC 3810 §5.
    fn send_mld(&mut self, ctx: &mut Ctx<'_, '_>, index: usize, dst: Ipv6Addr, length: usize) -> Result<(), TxError> {
        let src = self.ifaces[index].link_local().unwrap_or(Ipv6Addr::UNSPECIFIED);
        let message = &mut ctx.tx[HEADROOM..HEADROOM + length];
        message[2..4].fill(0);
        let sum = checksum::transport(IpAddr::V6(src), IpAddr::V6(dst), PROTO_ICMPV6, message);
        message[2..4].copy_from_slice(&sum.to_be_bytes());
        let options = mcast::IPV6_ROUTER_ALERT.len();
        ctx.tx[HEADROOM - options..HEADROOM].copy_from_slice(&mcast::IPV6_ROUTER_ALERT);
        let start = HEADROOM - options - IPV6_HEADER;
        write_ipv6(
            &mut ctx.tx[start..],
            src,
            dst,
            IPV6_HOP_BY_HOP,
            mcast::HOP_LIMIT,
            options + length,
        );
        let next = Next::Ethernet {
            iface: index,
            mac: ipv6_multicast_mac(dst),
        };
        self.deliver(ctx, next, ETHERTYPE_IPV6, start, IPV6_HEADER + options + length)
    }

    fn apply_dhcp(&mut self, ctx: &mut Ctx<'_, '_>, index: usize, change: dhcpv4::Change) {
        match change {
            dhcpv4::Change::Nothing => {}
            dhcpv4::Change::Bound(lease) => {
                self.ifaces[index].ipv4 = Some(Ipv4Config {
                    address: lease.address,
                    prefix: lease.prefix,
                    gateway: lease.router,
                    dns: lease.dns,
                });
                ctx.addresses_changed = true;
            }
            dhcpv4::Change::Lost => {
                self.ifaces[index].ipv4 = None;
                self.arp.retain(|(interface, _)| usize::from(interface) != index);
                ctx.addresses_changed = true;
            }
        }
    }

    fn poll_dhcp(&mut self, ctx: &mut Ctx<'_, '_>, index: usize) {
        let Some(client) = &mut self.ifaces[index].dhcp else {
            return;
        };
        let start = HEADROOM + UDP_HEADER;
        let (outgoing, change) = client.poll(ctx.now, &mut ctx.tx[start..]);
        self.apply_dhcp(ctx, index, change);
        let Some(outgoing) = outgoing else {
            return;
        };
        let length = UDP_HEADER + outgoing.length;
        let (route, dst) = match outgoing.unicast {
            Some(server) => match self.route(ctx, IpAddr::V4(server), None) {
                Ok(route) => (route, server),
                // It gets to try again. That'll be by broadcast in the end, if it comes to that.
                Err(_) => return,
            },
            None => (
                Route {
                    next: Next::Ethernet {
                        iface: index,
                        mac: BROADCAST_MAC,
                    },
                    src: IpAddr::V4(
                        self.ifaces[index]
                            .ipv4
                            .map_or(Ipv4Addr::UNSPECIFIED, |config| config.address),
                    ),
                },
                Ipv4Addr::BROADCAST,
            ),
        };
        write_udp(
            &mut ctx.tx[HEADROOM..HEADROOM + length],
            route.src,
            IpAddr::V4(dst),
            dhcpv4::CLIENT_PORT,
            dhcpv4::SERVER_PORT,
        );
        // Lost, if it comes to that, it's sent again by the client's own timer.
        let _ = self.transmit(ctx, route, IpAddr::V4(dst), PROTO_UDP, length);
    }

    fn apply_dhcp6(&mut self, ctx: &mut Ctx<'_, '_>, index: usize, change: dhcpv6::Change) {
        let now = ctx.now;
        let lease = match change {
            dhcpv6::Change::Nothing => return,
            dhcpv6::Change::Bound(lease) => lease,
            dhcpv6::Change::Lost(_) => dhcpv6::Lease::default(),
        };
        let given = lease.address.map(|(address, _)| address);
        let interface = &mut self.ifaces[index];
        // An address it had that isn't the one it has now goes.
        if let Some(old) = interface.dhcp6_address
            && Some(old) != given
            && let Some(slot) = interface.v6_slot(old)
        {
            interface.v6[slot] = NO_V6;
        }
        interface.dhcp6_address = given;
        if lease.dns.is_some() {
            interface.v6_dns = lease.dns;
        }
        // RFC 8415 §21.6: no prefix length comes with it, and what's on the link is for routers to say.
        if let Some((address, valid_until)) = lease.address {
            self.add_v6_address(index, address, 128, valid_until, now);
        }
        ctx.addresses_changed = true;
    }

    fn poll_dhcp6(&mut self, ctx: &mut Ctx<'_, '_>, index: usize) {
        let Some(client) = &mut self.ifaces[index].dhcp6 else {
            return;
        };
        let start = HEADROOM + UDP_HEADER;
        let (outgoing, change) = client.poll(ctx.now, &mut ctx.tx[start..start + dhcpv6::MESSAGE]);
        self.apply_dhcp6(ctx, index, change);
        let Some(outgoing) = outgoing else {
            return;
        };
        // From the link-local address, once there is one: until then, it's as if lost, and sent again.
        let Some(src) = self.ifaces[index].link_local() else {
            return;
        };
        let length = UDP_HEADER + outgoing.length;
        let dst = IpAddr::V6(dhcpv6::SERVERS);
        write_udp(
            &mut ctx.tx[HEADROOM..HEADROOM + length],
            IpAddr::V6(src),
            dst,
            dhcpv6::CLIENT_PORT,
            dhcpv6::SERVER_PORT,
        );
        let route = Route {
            next: Next::Ethernet {
                iface: index,
                mac: ipv6_multicast_mac(dhcpv6::SERVERS),
            },
            src: IpAddr::V6(src),
        };
        let _ = self.transmit_ttl(ctx, route, dst, PROTO_UDP, length, MULTICAST_TTL);
    }

    fn poll_ndp(&mut self, ctx: &mut Ctx<'_, '_>, index: usize) {
        let now = ctx.now;
        for slot in 0..V6_ADDRESSES {
            let address = self.ifaces[index].v6[slot];
            match address.state {
                V6State::Tentative { until, asked } => {
                    if !asked {
                        self.ifaces[index].v6[slot].state = V6State::Tentative { until, asked: true };
                        let target = address.address;
                        self.send_ns(ctx, index, Ipv6Addr::UNSPECIFIED, solicited_node(target), target);
                    } else if now >= until {
                        self.ifaces[index].v6[slot].state = V6State::Preferred;
                        ctx.addresses_changed = true;
                    }
                }
                V6State::Preferred | V6State::Duplicate => {
                    if now >= address.valid_until {
                        self.ifaces[index].v6[slot] = NO_V6;
                        ctx.addresses_changed = true;
                    }
                }
                V6State::Free => {}
            }
        }
        for slot in 0..V6_ROUTERS {
            if self.ifaces[index].routers[slot].is_some_and(|router| now >= router.until) {
                self.ifaces[index].routers[slot] = None;
            }
        }
        // Asking for routers, a few times, once there's an address to ask from.
        let interface = &self.ifaces[index];
        if interface.rs_tries < RS_TRIES
            && now >= interface.rs_next
            && interface.routers.iter().all(Option::is_none)
            && let Some(source) = interface.link_local()
        {
            let mac = interface.mac;
            let interface = &mut self.ifaces[index];
            interface.rs_tries += 1;
            interface.rs_next = now + RS_INTERVAL_MS;
            let mut option = [NDP_OPT_SOURCE_MAC, 1, 0, 0, 0, 0, 0, 0];
            option[2..].copy_from_slice(&mac);
            let dst_mac = ipv6_multicast_mac(ALL_ROUTERS);
            self.send_ndp(ctx, index, source, ALL_ROUTERS, dst_mac, NDP_RS, [0; 4], &[], &option);
        }
    }

    // Finding where things are.

    /// The source address for a destination, if there's a way there. Doesn't look at the link, and so
    /// doesn't need anything from it.
    fn source_for(&self, dst: IpAddr, bound: Option<IpAddr>) -> Option<IpAddr> {
        match dst {
            IpAddr::V4(dst) => {
                if !F::IPV4 {
                    return None;
                }
                if dst.is_loopback() || self.is_ours_v4(dst) {
                    let own = if dst.is_loopback() { Ipv4Addr::LOCALHOST } else { dst };
                    return F::LOOPBACK.then_some(bound.unwrap_or(IpAddr::V4(own)));
                }
                let (_, config) = self.iface_for_v4(dst)?;
                Some(bound.unwrap_or(IpAddr::V4(config.address)))
            }
            IpAddr::V6(dst) => {
                if !F::IPV6 {
                    return None;
                }
                if dst.is_loopback() || self.is_ours_v6(dst) {
                    let own = if dst.is_loopback() { Ipv6Addr::LOCALHOST } else { dst };
                    return F::LOOPBACK.then_some(bound.unwrap_or(IpAddr::V6(own)));
                }
                let index = self.iface_for_v6(dst)?;
                let interface = &self.ifaces[index];
                let source = if dst.is_unicast_link_local() || dst.is_multicast() {
                    interface.link_local()
                } else {
                    interface.global_v6().or(interface.link_local())
                };
                bound.or(source.map(IpAddr::V6))
            }
        }
    }

    fn is_ours_v4(&self, address: Ipv4Addr) -> bool {
        self.ifaces
            .iter()
            .any(|i| i.ipv4.is_some_and(|config| config.address == address))
    }

    fn is_ours_v6(&self, address: Ipv6Addr) -> bool {
        self.ifaces.iter().any(|i| i.present && i.has_v6(address))
    }

    fn iface_for_v4(&self, dst: Ipv4Addr) -> Option<(usize, Ipv4Config)> {
        let configured = || {
            self.ifaces
                .iter()
                .enumerate()
                .filter(|(_, i)| i.present && !i.failed)
                .filter_map(|(index, i)| Some((index, i.ipv4?)))
        };
        if dst.is_broadcast() || dst.is_multicast() {
            return configured().next();
        }
        self.next_hop_v4(dst).map(|(index, config, _)| (index, config))
    }

    fn usable(&self, index: u8) -> bool {
        self.ifaces
            .get(usize::from(index))
            .is_some_and(|i| i.present && !i.failed)
    }

    /// Which interface reaches a unicast `dst`, and through what: an interface's own network, then the route
    /// with the longest prefix, then any interface's gateway.
    fn next_hop_v4(&self, dst: Ipv4Addr) -> Option<(usize, Ipv4Config, Ipv4Addr)> {
        let configured = || {
            self.ifaces
                .iter()
                .enumerate()
                .filter(|(_, i)| i.present && !i.failed)
                .filter_map(|(index, i)| Some((index, i.ipv4?)))
        };
        if let Some((index, config)) = configured().find(|(_, config)| config.on_link(dst)) {
            return Some((index, config, dst));
        }
        if F::IPV4_ROUTE
            && let Some(route) = self.routes.lookup(IpAddr::V4(dst), |index| self.usable(index))
            && let Some(config) = self.ifaces[usize::from(route.iface)].ipv4
        {
            let hop = match route.gateway {
                Some(IpAddr::V4(gateway)) => gateway,
                _ => dst,
            };
            return Some((usize::from(route.iface), config, hop));
        }
        configured().find_map(|(index, config)| Some((index, config, config.gateway?)))
    }

    /// The same for IPv6: the interface, and the neighbour to send to.
    fn next_hop_v6(&self, dst: Ipv6Addr) -> Option<(usize, Ipv6Addr)> {
        let usable = || self.ifaces.iter().enumerate().filter(|(_, i)| i.present && !i.failed);
        if dst.is_unicast_link_local() || dst.is_multicast() {
            return usable()
                .find(|(_, i)| i.link_local().is_some())
                .map(|(index, _)| (index, dst));
        }
        let on_link = usable().find(|(_, i)| {
            i.v6.iter()
                .any(|a| matches!(a.state, V6State::Preferred) && v6_on_link(a.address, dst, a.prefix))
        });
        if let Some((index, _)) = on_link {
            return Some((index, dst));
        }
        if F::IPV6_ROUTE
            && let Some(route) = self.routes.lookup(IpAddr::V6(dst), |index| self.usable(index))
        {
            let hop = match route.gateway {
                Some(IpAddr::V6(gateway)) => gateway,
                _ => dst,
            };
            return Some((usize::from(route.iface), hop));
        }
        usable().find_map(|(index, i)| Some((index, i.routers.iter().flatten().next()?.address)))
    }

    fn iface_for_v6(&self, dst: Ipv6Addr) -> Option<usize> {
        self.next_hop_v6(dst).map(|(index, _)| index)
    }

    fn route(&mut self, ctx: &mut Ctx<'_, '_>, dst: IpAddr, bound: Option<IpAddr>) -> Result<Route, TxError> {
        let src = self.source_for(dst, bound).ok_or(TxError::NoRoute)?;
        match dst {
            IpAddr::V4(dst) => {
                if dst.is_loopback() || self.is_ours_v4(dst) {
                    return Ok(Route {
                        next: Next::Loopback,
                        src,
                    });
                }
                let (iface, config) = self.iface_for_v4(dst).ok_or(TxError::NoRoute)?;
                if self.ifaces[iface].point_to_point {
                    return Ok(Route {
                        next: Next::PointToPoint { iface },
                        src,
                    });
                }
                let mac = if dst.is_broadcast() || (config.prefix < 31 && dst == config.broadcast()) {
                    BROADCAST_MAC
                } else if dst.is_multicast() {
                    ipv4_multicast_mac(dst)
                } else {
                    let (_, _, hop) = self.next_hop_v4(dst).ok_or(TxError::NoRoute)?;
                    self.resolve_v4(ctx, iface, config.address, hop)?
                };
                Ok(Route {
                    next: Next::Ethernet { iface, mac },
                    src,
                })
            }
            IpAddr::V6(dst) => {
                if dst.is_loopback() || self.is_ours_v6(dst) {
                    return Ok(Route {
                        next: Next::Loopback,
                        src,
                    });
                }
                let iface = self.iface_for_v6(dst).ok_or(TxError::NoRoute)?;
                if self.ifaces[iface].point_to_point {
                    return Ok(Route {
                        next: Next::PointToPoint { iface },
                        src,
                    });
                }
                let mac = if dst.is_multicast() {
                    ipv6_multicast_mac(dst)
                } else {
                    let (_, hop) = self.next_hop_v6(dst).ok_or(TxError::NoRoute)?;
                    let IpAddr::V6(source) = src else {
                        return Err(TxError::NoRoute);
                    };
                    self.resolve_v6(ctx, iface, source, hop)?
                };
                Ok(Route {
                    next: Next::Ethernet { iface, mac },
                    src,
                })
            }
        }
    }

    fn resolve_v4(
        &mut self,
        ctx: &mut Ctx<'_, '_>,
        iface: usize,
        source: Ipv4Addr,
        hop: Ipv4Addr,
    ) -> Result<[u8; 6], TxError> {
        match self.arp.lookup((iface as u8, hop), ctx.now) {
            Lookup::Found(mac) => Ok(mac),
            Lookup::Ask => {
                let mine = self.ifaces[iface].mac;
                self.send_arp(ctx, iface, ARP_REQUEST, mine, source, BROADCAST_MAC, [0; 6], hop);
                Err(TxError::Resolving)
            }
            Lookup::Wait => Err(TxError::Resolving),
            Lookup::Unreachable => Err(TxError::Unreachable),
        }
    }

    fn resolve_v6(
        &mut self,
        ctx: &mut Ctx<'_, '_>,
        iface: usize,
        source: Ipv6Addr,
        hop: Ipv6Addr,
    ) -> Result<[u8; 6], TxError> {
        match self.ndp.lookup((iface as u8, hop), ctx.now) {
            Lookup::Found(mac) => Ok(mac),
            Lookup::Ask => {
                self.send_ns(ctx, iface, source, solicited_node(hop), hop);
                Err(TxError::Resolving)
            }
            Lookup::Wait => Err(TxError::Resolving),
            Lookup::Unreachable => Err(TxError::Unreachable),
        }
    }

    // Going out.

    /// How long an interface's Ethernet header is: with a tag, for a VLAN's.
    fn header_length(&self, iface: usize) -> usize {
        if F::VLAN && self.ifaces[iface].vlan().is_some() {
            ETHERNET_HEADER + VLAN_TAG
        } else {
            ETHERNET_HEADER
        }
    }

    /// Writes an interface's Ethernet header, tagged for a VLAN's, and says how long it is.
    fn write_header(&self, iface: usize, out: &mut [u8], dst: [u8; 6], ethertype: u16) -> usize {
        let interface = &self.ifaces[iface];
        match interface.vlan() {
            Some((_, vid)) if F::VLAN => {
                write_tagged_ethernet(out, dst, interface.mac, vid, ethertype);
                ETHERNET_HEADER + VLAN_TAG
            }
            _ => {
                write_ethernet(out, dst, interface.mac, ethertype);
                ETHERNET_HEADER
            }
        }
    }

    fn send_link(&mut self, ctx: &mut Ctx<'_, '_>, iface: usize, frame: &[u8]) -> Result<(), TxError> {
        // A bridge's go out of the port its destination is on, or all of them.
        if F::BRIDGE && self.ifaces[iface].is_bridge() {
            let Some(dst) = frame.first_chunk::<6>() else {
                return Err(TxError::Lost);
            };
            if let Some(port) = self.fdb.lookup(*dst, ctx.now) {
                return self.send_device(ctx, usize::from(port), frame);
            }
            return self.flood(ctx, iface, None, frame);
        }
        // A VLAN's frames go on its parent's device.
        let device = match self.ifaces[iface].vlan() {
            Some((parent, _)) if F::VLAN => usize::from(parent),
            _ => iface,
        };
        self.send_device(ctx, device, frame)
    }

    /// Sends a frame out of every port of `bridge` but the one it came in by, and says it's gone if it's gone
    /// out of any.
    fn flood(
        &mut self,
        ctx: &mut Ctx<'_, '_>,
        bridge: usize,
        from: Option<usize>,
        frame: &[u8],
    ) -> Result<(), TxError> {
        let mut outcome = Err(TxError::Lost);
        for port in 0..IFACES {
            let interface = &self.ifaces[port];
            if interface.present && interface.port_of() == Some(bridge as u8) && Some(port) != from {
                let sent = self.send_device(ctx, port, frame);
                if outcome.is_err() {
                    outcome = sent;
                }
            }
        }
        outcome
    }

    fn send_device(&mut self, ctx: &mut Ctx<'_, '_>, device: usize, frame: &[u8]) -> Result<(), TxError> {
        if F::CAPTURE {
            self.capture(ctx, device, frame);
        }
        let iface = device;
        let Some(Some(link)) = ctx.links.get_mut(device) else {
            return Err(TxError::Lost);
        };
        match link.send(frame) {
            Ok(()) => {
                self.stats.frames_out = self.stats.frames_out.wrapping_add(1);
                Ok(())
            }
            Err(LinkError::Busy) => {
                ctx.blocked = true;
                self.stats.frames_blocked = self.stats.frames_blocked.wrapping_add(1);
                Err(TxError::Busy)
            }
            Err(LinkError::BadFrame) => Err(TxError::Lost),
            Err(LinkError::Failed) => {
                self.ifaces[iface].failed = true;
                Err(TxError::Lost)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn send_arp(
        &mut self,
        ctx: &mut Ctx<'_, '_>,
        iface: usize,
        operation: u16,
        sender_mac: [u8; 6],
        sender_ip: Ipv4Addr,
        dst_mac: [u8; 6],
        target_mac: [u8; 6],
        target_ip: Ipv4Addr,
    ) {
        let mut frame = [0; MIN_FRAME + VLAN_TAG];
        let header = self.write_header(iface, &mut frame, dst_mac, ETHERTYPE_ARP);
        Arp {
            operation,
            sender_mac,
            sender_ip,
            target_mac,
            target_ip,
        }
        .write(&mut frame[header..]);
        // What can't go now gets asked again, or the other end does.
        let _ = self.send_link(ctx, iface, &frame[..MIN_FRAME + header - ETHERNET_HEADER]);
    }

    fn send_ns(&mut self, ctx: &mut Ctx<'_, '_>, iface: usize, src: Ipv6Addr, dst: Ipv6Addr, target: Ipv6Addr) {
        let mac = self.ifaces[iface].mac;
        let mut option = [NDP_OPT_SOURCE_MAC, 1, 0, 0, 0, 0, 0, 0];
        option[2..].copy_from_slice(&mac);
        let options: &[u8] = if src.is_unspecified() { &[] } else { &option };
        self.send_ndp(
            ctx,
            iface,
            src,
            dst,
            ipv6_multicast_mac(dst),
            NDP_NS,
            [0; 4],
            &target.octets(),
            options,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn send_ndp(
        &mut self,
        ctx: &mut Ctx<'_, '_>,
        iface: usize,
        src: Ipv6Addr,
        dst: Ipv6Addr,
        dst_mac: [u8; 6],
        kind: u8,
        rest: [u8; 4],
        body: &[u8],
        options: &[u8],
    ) {
        let mut frame = [0; ETHERNET_HEADER + VLAN_TAG + IPV6_HEADER + ICMP_HEADER + 16 + 8];
        let length = ICMP_HEADER + body.len() + options.len();
        let header = self.write_header(iface, &mut frame, dst_mac, ETHERTYPE_IPV6);
        let total = header + IPV6_HEADER + length;
        write_ipv6(&mut frame[header..], src, dst, PROTO_ICMPV6, NDP_HOP_LIMIT, length);
        let icmp = &mut frame[header + IPV6_HEADER..total];
        icmp[ICMP_HEADER..ICMP_HEADER + body.len()].copy_from_slice(body);
        icmp[ICMP_HEADER + body.len()..].copy_from_slice(options);
        write_icmp(icmp, kind, 0, rest, Some((src, dst)));
        let _ = self.send_link(ctx, iface, &frame[..total]);
    }

    /// Sends what's at `ctx.tx[HEADROOM..HEADROOM + length]`, with its checksum already right for the route.
    fn transmit(
        &mut self,
        ctx: &mut Ctx<'_, '_>,
        route: Route,
        dst: IpAddr,
        protocol: u8,
        length: usize,
    ) -> Result<(), TxError> {
        self.transmit_ttl(ctx, route, dst, protocol, length, TTL)
    }

    /// As [`Stack::transmit`], with a TTL or hop limit of its own.
    fn transmit_ttl(
        &mut self,
        ctx: &mut Ctx<'_, '_>,
        route: Route,
        dst: IpAddr,
        protocol: u8,
        length: usize,
        ttl: u8,
    ) -> Result<(), TxError> {
        match (route.src, dst) {
            (IpAddr::V4(src), IpAddr::V4(dst)) => self.transmit_v4(ctx, route.next, src, dst, protocol, length, ttl),
            (IpAddr::V6(src), IpAddr::V6(dst)) => self.transmit_v6(ctx, route.next, src, dst, protocol, length, ttl),
            _ => Err(TxError::NoRoute),
        }
    }

    fn deliver(
        &mut self,
        ctx: &mut Ctx<'_, '_>,
        next: Next,
        ethertype: u16,
        start: usize,
        length: usize,
    ) -> Result<(), TxError> {
        match next {
            Next::Loopback => {
                if self.loopback.push(LOOP_META, &ctx.tx[start..start + length]) {
                    Ok(())
                } else {
                    ctx.blocked = true;
                    Err(TxError::Busy)
                }
            }
            Next::PointToPoint { iface } => {
                let tx = core::mem::take(&mut ctx.tx);
                let result = self.send_link(ctx, iface, &tx[start..start + length]);
                ctx.tx = tx;
                result
            }
            Next::Ethernet { iface, mac } => {
                let header = self.header_length(iface);
                let from = start - header;
                self.write_header(iface, &mut ctx.tx[from..], mac, ethertype);
                let mut end = start + length;
                let least = MIN_FRAME + header - ETHERNET_HEADER;
                if end - from < least {
                    ctx.tx[end..from + least].fill(0);
                    end = from + least;
                }
                let tx = core::mem::take(&mut ctx.tx);
                let result = self.send_link(ctx, iface, &tx[from..end]);
                ctx.tx = tx;
                result
            }
        }
    }

    /// The most an IP packet going this way to `destination` can be: the path's MTU, if that's known and less.
    fn mtu_to(&self, next: Next, destination: IpAddr) -> usize {
        let link = self.mtu_of(next);
        if !(F::IPV4_PMTU || F::IPV6_PMTU) {
            return link;
        }
        // The time doesn't matter much here: one that's ended is only as old as ten minutes.
        let now = self.second.saturating_mul(1000);
        self.path_mtu(destination, now)
            .map_or(link, |mtu| link.min(usize::from(mtu)))
    }

    /// The most an IP packet going this way can be.
    fn mtu_of(&self, next: Next) -> usize {
        match next {
            Next::Loopback => ETHERNET_MTU,
            Next::Ethernet { iface, .. } | Next::PointToPoint { iface } => usize::from(self.ifaces[iface].mtu),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn transmit_v4(
        &mut self,
        ctx: &mut Ctx<'_, '_>,
        next: Next,
        src: Ipv4Addr,
        dst: Ipv4Addr,
        protocol: u8,
        length: usize,
        ttl: u8,
    ) -> Result<(), TxError> {
        self.ip_id = self.ip_id.wrapping_add(1);
        let id = self.ip_id;
        let header = |payload_len, more_fragments, fragment_offset, dont_fragment| Ipv4Write {
            src,
            dst,
            protocol,
            ttl,
            id,
            dont_fragment,
            more_fragments,
            fragment_offset,
            payload_len,
        };
        let mtu = self.mtu_to(next, IpAddr::V4(dst));
        if IPV4_HEADER + length <= mtu {
            let start = HEADROOM - IPV4_HEADER;
            write_ipv4(&mut ctx.tx[start..], &header(length, false, 0, protocol == PROTO_TCP));
            return self.deliver(ctx, next, ETHERTYPE_IPV4, start, IPV4_HEADER + length);
        }
        if !F::IPV4_FRAGMENT {
            return Err(TxError::Lost);
        }
        let chunk = (mtu - IPV4_HEADER) & !7;
        let mut offset = 0;
        while offset < length {
            let size = chunk.min(length - offset);
            let more = offset + size < length;
            // Each header goes over the end of what's already been sent.
            let start = HEADROOM + offset - IPV4_HEADER;
            write_ipv4(&mut ctx.tx[start..], &header(size, more, offset as u16, false));
            match self.deliver(ctx, next, ETHERTYPE_IPV4, start, IPV4_HEADER + size) {
                Ok(()) => {}
                Err(TxError::Busy) if offset == 0 => return Err(TxError::Busy),
                Err(_) => return Err(TxError::Lost),
            }
            offset += size;
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn transmit_v6(
        &mut self,
        ctx: &mut Ctx<'_, '_>,
        next: Next,
        src: Ipv6Addr,
        dst: Ipv6Addr,
        protocol: u8,
        length: usize,
        hop_limit: u8,
    ) -> Result<(), TxError> {
        let mtu = self.mtu_to(next, IpAddr::V6(dst));
        if IPV6_HEADER + length <= mtu {
            let start = HEADROOM - IPV6_HEADER;
            write_ipv6(&mut ctx.tx[start..], src, dst, protocol, hop_limit, length);
            return self.deliver(ctx, next, ETHERTYPE_IPV6, start, IPV6_HEADER + length);
        }
        if !F::IPV6_FRAGMENT {
            return Err(TxError::Lost);
        }
        self.ipv6_fragment_id = self.ipv6_fragment_id.wrapping_add(1);
        let id = self.ipv6_fragment_id;
        let chunk = (mtu - IPV6_HEADER - IPV6_FRAGMENT_HEADER) & !7;
        let mut offset = 0;
        while offset < length {
            let size = chunk.min(length - offset);
            let more = offset + size < length;
            let start = HEADROOM + offset - IPV6_HEADER - IPV6_FRAGMENT_HEADER;
            write_ipv6(
                &mut ctx.tx[start..],
                src,
                dst,
                IPV6_FRAGMENT,
                hop_limit,
                IPV6_FRAGMENT_HEADER + size,
            );
            let header = start + IPV6_HEADER;
            ctx.tx[header] = protocol;
            ctx.tx[header + 1] = 0;
            let bits = offset as u16 | u16::from(more);
            ctx.tx[header + 2..header + 4].copy_from_slice(&bits.to_be_bytes());
            ctx.tx[header + 4..header + 8].copy_from_slice(&id.to_be_bytes());
            match self.deliver(
                ctx,
                next,
                ETHERTYPE_IPV6,
                start,
                IPV6_HEADER + IPV6_FRAGMENT_HEADER + size,
            ) {
                Ok(()) => {}
                Err(TxError::Busy) if offset == 0 => return Err(TxError::Busy),
                Err(_) => return Err(TxError::Lost),
            }
            offset += size;
        }
        Ok(())
    }

    fn flush_udp(&mut self, ctx: &mut Ctx<'_, '_>) {
        for index in 0..UDPS {
            if !self.udp[index].open && !self.udp[index].draining {
                continue;
            }
            ctx.capturing_capture = F::CAPTURE && self.capture.is_some_and(|(handle, _)| handle.0 == index);
            while let Some((dst, length)) = self.udp[index].tx.peek() {
                let bound = self.udp[index].local_ip;
                let route = match self.route(ctx, dst.ip(), bound) {
                    Ok(route) => route,
                    Err(TxError::Resolving | TxError::Busy) => break,
                    Err(_) => {
                        // It can't go, and nothing's going to change that soon. Tell whoever sent it.
                        self.stats.udp_undeliverable = self.stats.udp_undeliverable.wrapping_add(1);
                        let slot = &mut self.udp[index];
                        slot.tx.drop_front();
                        slot.undeliverable = true;
                        continue;
                    }
                };
                let total = UDP_HEADER + length;
                let start = HEADROOM + UDP_HEADER;
                let port = self.udp[index].port;
                self.udp[index].tx.peek_data(&mut ctx.tx[start..start + length]);
                write_udp(
                    &mut ctx.tx[HEADROOM..HEADROOM + total],
                    route.src,
                    dst.ip(),
                    port,
                    dst.port(),
                );
                let ttl = if dst.ip().is_multicast() {
                    self.udp[index].multicast_ttl
                } else {
                    TTL
                };
                match self.transmit_ttl(ctx, route, dst.ip(), PROTO_UDP, total, ttl) {
                    Ok(()) | Err(TxError::Lost) => self.udp[index].tx.drop_front(),
                    Err(_) => return,
                }
            }
            let slot = &mut self.udp[index];
            slot.draining &= !slot.tx.is_empty();
        }
    }

    fn flush_tcp(&mut self, ctx: &mut Ctx<'_, '_>) {
        if TCPS == 0 {
            return;
        }
        self.tcp_turn = (self.tcp_turn + 1) % TCPS;
        for step in 0..TCPS {
            let index = (self.tcp_turn + step) % TCPS;
            if !self.tcp[index].open {
                continue;
            }
            self.tcp[index].tcb.tick(ctx.now);
            for _ in 0..TCP_SEGMENTS_PER_POLL {
                let Some(segment) = self.tcp[index].tcb.next_segment() else {
                    break;
                };
                let Some(remote) = self.tcp[index].remote else {
                    break;
                };
                let bound = self.tcp[index].local_ip;
                let route = match self.route(ctx, remote.ip(), bound) {
                    Ok(route) => route,
                    Err(TxError::Resolving | TxError::Busy) => break,
                    Err(_) => {
                        // There's no getting there. A connection already up might get there
                        // again, so it goes on as if this was lost on the way, and times out if not.
                        let tcb = &mut self.tcp[index].tcb;
                        if tcb.is_connecting() {
                            tcb.unreachable();
                        } else {
                            tcb.segment_sent(&segment, ctx.now);
                        }
                        break;
                    }
                };
                let header = TcpWrite {
                    src_port: self.tcp[index].port,
                    dst_port: remote.port(),
                    seq: segment.seq,
                    ack: segment.ack,
                    flags: segment.flags,
                    window: segment.window,
                    mss: segment.mss,
                };
                let header_len = header.header_len();
                let total = header_len + segment.data_len;
                self.tcp[index]
                    .tcb
                    .write_data(&segment, &mut ctx.tx[HEADROOM + header_len..HEADROOM + total]);
                write_tcp(&mut ctx.tx[HEADROOM..HEADROOM + total], &header, route.src, remote.ip());
                match self.transmit(ctx, route, remote.ip(), PROTO_TCP, total) {
                    Ok(()) | Err(TxError::Lost) => self.tcp[index].tcb.segment_sent(&segment, ctx.now),
                    Err(_) => return,
                }
            }
        }
        for slot in &mut self.tcp {
            // Done with, and nobody left to tell about it: its owner has let go, or nobody ever accepted it.
            if slot.open
                && (slot.tcb.is_orphan() || slot.parent.is_some())
                && slot.tcb.state() == TcpState::Closed
                && slot.tcb.next_segment().is_none()
            {
                slot.open = false;
            }
        }
    }

    fn flush_pings(&mut self, ctx: &mut Ctx<'_, '_>) {
        for index in 0..PINGS {
            let ping = self.pings[index];
            if ping.state != PingState::ToSend {
                continue;
            }
            let Ok(route) = self.route(ctx, ping.target, None) else {
                continue;
            };
            let total = ICMP_HEADER + ping.length;
            for at in 0..ping.length {
                ctx.tx[HEADROOM + ICMP_HEADER + at] = Self::ping_pattern(ping.id, at);
            }
            let mut rest = [0; 4];
            rest[..2].copy_from_slice(&ping.id.to_be_bytes());
            rest[2..].copy_from_slice(&ping.seq.to_be_bytes());
            let icmp = &mut ctx.tx[HEADROOM..HEADROOM + total];
            let protocol = match (ping.target, route.src) {
                (IpAddr::V6(dst), IpAddr::V6(src)) => {
                    write_icmp(icmp, ICMPV6_ECHO_REQUEST, 0, rest, Some((src, dst)));
                    PROTO_ICMPV6
                }
                _ => {
                    write_icmp(icmp, ICMP_ECHO_REQUEST, 0, rest, None);
                    PROTO_ICMP
                }
            };
            if self.transmit(ctx, route, ping.target, protocol, total).is_ok() {
                self.pings[index].state = PingState::Waiting;
                self.pings[index].sent_at = ctx.now;
            }
        }
    }

    // Coming in.

    fn input_frame(&mut self, ctx: &mut Ctx<'_, '_>, iface: usize, frame: &[u8]) {
        if F::CAPTURE {
            self.capture(ctx, iface, frame);
        }
        if F::PACKET && PACKETS > 0 {
            self.input_packet(iface, frame);
        }
        if F::BRIDGE
            && let Some(bridge) = self.ifaces[iface].port_of()
        {
            self.input_bridged(ctx, iface, usize::from(bridge), frame);
            return;
        }
        self.input_local(ctx, iface, frame);
    }

    /// A frame a bridge's port took in, as IEEE 802.1D's relay does: learned, forwarded, and the bridge's own
    /// if it's to the bridge or a group. Never back out of the port it came in by.
    fn input_bridged(&mut self, ctx: &mut Ctx<'_, '_>, port: usize, bridge: usize, frame: &[u8]) {
        let Some(ethernet) = Ethernet::parse(frame) else {
            self.stats.malformed = self.stats.malformed.wrapping_add(1);
            return;
        };
        if ethernet.src[0] & 1 != 0 {
            self.stats.malformed = self.stats.malformed.wrapping_add(1);
            return;
        }
        self.fdb.learn(ethernet.src, port as u8, ctx.now, F::BRIDGE_AGEING_MS);
        let own = self.ifaces[bridge].mac;
        let group = ethernet.dst[0] & 1 != 0;
        // IEEE 802.1D's reserved group addresses, 01-80-C2-00-00-00 to 0F, are for a bridge and never relayed.
        let reserved = ethernet.dst[..5] == [0x01, 0x80, 0xc2, 0, 0] && ethernet.dst[5] < 0x10;
        if ethernet.dst != own && !reserved {
            let sent = match self.fdb.lookup(ethernet.dst, ctx.now) {
                Some(out) if !group => {
                    // Where it's from is where it's for: it's there already.
                    if usize::from(out) == port {
                        return;
                    }
                    self.send_device(ctx, usize::from(out), frame)
                }
                _ => self.flood(ctx, bridge, Some(port), frame),
            };
            if sent.is_ok() {
                self.stats.bridged = self.stats.bridged.wrapping_add(1);
            }
        }
        if ethernet.dst == own || group {
            self.input_local(ctx, bridge, frame);
        }
    }

    fn input_local(&mut self, ctx: &mut Ctx<'_, '_>, iface: usize, frame: &[u8]) {
        let Some(ethernet) = Ethernet::parse(frame) else {
            self.stats.malformed = self.stats.malformed.wrapping_add(1);
            return;
        };
        let mine = self.ifaces[iface].mac;
        if ethernet.src[0] & 1 != 0 || ethernet.src == mine {
            self.stats.malformed = self.stats.malformed.wrapping_add(1);
            return;
        }
        if ethernet.dst != mine && ethernet.dst[0] & 1 == 0 {
            self.stats.not_for_us = self.stats.not_for_us.wrapping_add(1);
            return;
        }
        ctx.to_our_mac = ethernet.dst == mine;
        let (mut iface, mut ethertype, mut payload) = (iface, ethernet.ethertype, ethernet.payload);
        if F::VLAN && ethertype == ETHERTYPE_VLAN {
            let Some(tag) = VlanTag::parse(payload) else {
                self.stats.malformed = self.stats.malformed.wrapping_add(1);
                return;
            };
            // A tag with only a priority in it is no VLAN's: the frame is the device's own interface's.
            if tag.vid != 0 {
                let device = iface as u8;
                let Some(vlan) = self
                    .ifaces
                    .iter()
                    .position(|i| i.present && i.vlan() == Some((device, tag.vid)))
                else {
                    self.stats.vlan_unknown = self.stats.vlan_unknown.wrapping_add(1);
                    return;
                };
                iface = vlan;
            }
            (ethertype, payload) = (tag.ethertype, tag.payload);
        }
        match ethertype {
            ETHERTYPE_ARP if F::IPV4 => self.input_arp(ctx, iface, payload),
            ETHERTYPE_IPV4 if F::IPV4 => self.input_v4(ctx, Some(iface), payload),
            ETHERTYPE_IPV6 if F::IPV6 => self.input_v6(ctx, Some(iface), payload),
            _ => self.stats.unknown_ethertype = self.stats.unknown_ethertype.wrapping_add(1),
        }
    }

    fn input_ip(&mut self, ctx: &mut Ctx<'_, '_>, iface: Option<usize>, packet: &[u8]) {
        match packet.first().map(|byte| byte >> 4) {
            Some(4) if F::IPV4 => self.input_v4(ctx, iface, packet),
            Some(6) if F::IPV6 => self.input_v6(ctx, iface, packet),
            _ => {}
        }
    }

    fn input_arp(&mut self, ctx: &mut Ctx<'_, '_>, iface: usize, payload: &[u8]) {
        let Some(arp) = Arp::parse(payload) else {
            self.stats.malformed = self.stats.malformed.wrapping_add(1);
            return;
        };
        if arp.sender_mac[0] & 1 != 0 || arp.sender_ip.is_multicast() || arp.sender_ip.is_broadcast() {
            return;
        }
        let key = (iface as u8, arp.sender_ip);
        let Some(config) = self.ifaces[iface].ipv4 else {
            return;
        };
        // Someone claiming our own address isn't believed.
        if arp.sender_ip == config.address {
            return;
        }
        if !arp.sender_ip.is_unspecified() {
            if arp.target_ip == config.address {
                self.arp.learn(key, arp.sender_mac, ctx.now);
            } else {
                self.arp.update(key, arp.sender_mac, ctx.now);
            }
        }
        if arp.operation == ARP_REQUEST && arp.target_ip == config.address {
            let mine = self.ifaces[iface].mac;
            self.send_arp(
                ctx,
                iface,
                ARP_REPLY,
                mine,
                config.address,
                arp.sender_mac,
                arp.sender_mac,
                arp.sender_ip,
            );
        }
    }

    fn input_v4(&mut self, ctx: &mut Ctx<'_, '_>, iface: Option<usize>, data: &[u8]) {
        let Some(ip) = Ipv4::parse(data) else {
            self.stats.malformed = self.stats.malformed.wrapping_add(1);
            return;
        };
        if ip.src.is_multicast() || ip.src.is_broadcast() {
            self.stats.malformed = self.stats.malformed.wrapping_add(1);
            return;
        }
        let mut broadcast = ip.dst.is_broadcast();
        let mut for_us = broadcast;
        match iface {
            Some(index) => {
                if ip.src.is_loopback() || ip.dst.is_loopback() {
                    self.stats.malformed = self.stats.malformed.wrapping_add(1);
                    return;
                }
                if let Some(config) = self.ifaces[index].ipv4 {
                    if ip.src == config.address {
                        self.stats.malformed = self.stats.malformed.wrapping_add(1);
                        return;
                    }
                    for_us |= ip.dst == config.address;
                    if config.prefix < 31 && ip.dst == config.broadcast() {
                        broadcast = true;
                        for_us = true;
                    }
                }
                // A group it's in: as a broadcast is, it's never answered with an error, or by TCP.
                if ip.dst.is_multicast() && self.hears_group(index, IpAddr::V4(ip.dst)) {
                    broadcast = true;
                    for_us = true;
                }
                // While there's no address, a server answers to the one it's about to give.
                if F::DHCPV4 && ip.protocol == PROTO_UDP && self.ifaces[index].dhcp.is_some_and(|c| c.is_waiting()) {
                    for_us = true;
                }
            }
            None => for_us = true,
        }
        if let Some(index) = iface
            && F::IPV4_FORWARDING
            && ctx.to_our_mac
            && !broadcast
        {
            // A router takes what's to any address of its own on any interface, as RFC 1122's weak host does.
            for_us |= self.is_ours_v4(ip.dst);
            // An answer to what the NAT sent out of this interface for someone inside goes back to them.
            if F::IPV4_NAT && for_us && self.ifaces[index].masquerade && self.nat_answer(ctx, index, ip.packet) {
                return;
            }
            // What comes in on the outside is only ever an answer: nothing from there is let in to an inside
            // address that nobody inside asked for, however it's sent.
            if !for_us && F::IPV4_NAT && self.ifaces[index].masquerade {
                self.forward_drop();
                return;
            }
            if !for_us && !ip.dst.is_multicast() {
                self.forward_v4(ctx, index, ip.packet, false);
                return;
            }
        }
        if !for_us {
            self.stats.not_for_us = self.stats.not_for_us.wrapping_add(1);
            return;
        }
        let (src, dst) = (IpAddr::V4(ip.src), IpAddr::V4(ip.dst));
        if ip.is_fragment() {
            // Never for broadcasts: a datagram this size to everyone isn't anything real.
            if !F::IPV4_FRAGMENT || broadcast {
                self.stats.fragments_dropped = self.stats.fragments_dropped.wrapping_add(1);
                return;
            }
            let key = FragmentKey {
                src,
                dst,
                id: u32::from(ip.id),
                protocol: ip.protocol,
            };
            let fragment = Fragment {
                offset: usize::from(ip.fragment_offset),
                more: ip.more_fragments,
                data: ip.payload,
            };
            self.add_fragment(ctx, iface, key, fragment);
            return;
        }
        self.input_transport(
            ctx,
            iface,
            src,
            dst,
            ip.protocol,
            ip.payload,
            Some(ip.packet),
            broadcast,
            0,
        );
    }

    fn add_fragment(&mut self, ctx: &mut Ctx<'_, '_>, iface: Option<usize>, key: FragmentKey, fragment: Fragment<'_>) {
        match self.fragments.add(key, fragment, ctx.now) {
            Outcome::Kept => {}
            Outcome::Dropped => self.stats.fragments_dropped = self.stats.fragments_dropped.wrapping_add(1),
            Outcome::Complete { slot, length } => {
                self.stats.reassembled = self.stats.reassembled.wrapping_add(1);
                let whole = core::mem::take(&mut ctx.reassembly);
                self.fragments.take(slot, length, whole);
                self.input_transport(
                    ctx,
                    iface,
                    key.src,
                    key.dst,
                    key.protocol,
                    &whole[..length],
                    None,
                    false,
                    0,
                );
                ctx.reassembly = whole;
            }
        }
    }

    fn input_v6(&mut self, ctx: &mut Ctx<'_, '_>, iface: Option<usize>, data: &[u8]) {
        let Some(ip) = Ipv6::parse(data) else {
            self.stats.malformed = self.stats.malformed.wrapping_add(1);
            return;
        };
        if ip.src.is_multicast() {
            self.stats.malformed = self.stats.malformed.wrapping_add(1);
            return;
        }
        let mut multicast = false;
        if let Some(index) = iface {
            if ip.src.is_loopback() || ip.dst.is_loopback() {
                self.stats.malformed = self.stats.malformed.wrapping_add(1);
                return;
            }
            let for_us = if ip.dst.is_multicast() {
                multicast = true;
                self.hears_group(index, IpAddr::V6(ip.dst))
            } else {
                self.ifaces[index].v6_slot(ip.dst).is_some() || (F::IPV6_FORWARDING && self.is_ours_v6(ip.dst))
            };
            if !for_us && F::IPV6_FORWARDING && !multicast && ctx.to_our_mac {
                if let Some(packet) = data.get(..IPV6_HEADER + ip.payload.len()) {
                    self.forward_v6(ctx, index, packet);
                }
                return;
            }
            if !for_us {
                self.stats.not_for_us = self.stats.not_for_us.wrapping_add(1);
                return;
            }
        }
        let Some(upper) = ipv6_upper_layer(ip.next_header, ip.payload) else {
            self.stats.malformed = self.stats.malformed.wrapping_add(1);
            return;
        };
        let (src, dst) = (IpAddr::V6(ip.src), IpAddr::V6(ip.dst));
        if let Some(fragment) = upper.fragment {
            if !F::IPV6_FRAGMENT || multicast {
                self.stats.fragments_dropped = self.stats.fragments_dropped.wrapping_add(1);
                return;
            }
            let key = FragmentKey {
                src,
                dst,
                id: fragment.id,
                protocol: upper.protocol,
            };
            let piece = Fragment {
                offset: usize::from(fragment.offset),
                more: fragment.more,
                data: upper.payload,
            };
            self.add_fragment(ctx, iface, key, piece);
            return;
        }
        let whole = data.get(..IPV6_HEADER + ip.payload.len());
        self.input_transport(
            ctx,
            iface,
            src,
            dst,
            upper.protocol,
            upper.payload,
            whole,
            multicast,
            ip.hop_limit,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn input_transport(
        &mut self,
        ctx: &mut Ctx<'_, '_>,
        iface: Option<usize>,
        src: IpAddr,
        dst: IpAddr,
        protocol: u8,
        payload: &[u8],
        // The whole of the packet, to quote in an error, unless it was put back together from pieces.
        packet: Option<&[u8]>,
        broadcast: bool,
        hop_limit: u8,
    ) {
        match protocol {
            PROTO_UDP if F::UDP => self.input_udp(ctx, iface, src, dst, payload, packet, broadcast),
            PROTO_TCP if F::TCP => {
                if !broadcast {
                    self.input_tcp(ctx, src, dst, payload);
                }
            }
            PROTO_ICMP if src.is_ipv4() => self.input_icmpv4(ctx, src, dst, payload, broadcast),
            mcast::PROTO_IGMP if src.is_ipv4() && iface.is_some() => {
                if let (Some(index), IpAddr::V4(dst)) = (iface, dst) {
                    self.input_igmp(ctx, index, dst, payload);
                }
            }
            PROTO_ICMPV6 if src.is_ipv6() => {
                if let (IpAddr::V6(src), IpAddr::V6(dst)) = (src, dst) {
                    self.input_icmpv6(ctx, iface, src, dst, hop_limit, payload, broadcast);
                }
            }
            _ => {
                self.stats.unknown_protocol = self.stats.unknown_protocol.wrapping_add(1);
                if !broadcast && let Some(packet) = packet {
                    self.icmp_error(ctx, src, dst, packet, true);
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn input_udp(
        &mut self,
        ctx: &mut Ctx<'_, '_>,
        iface: Option<usize>,
        src: IpAddr,
        dst: IpAddr,
        payload: &[u8],
        packet: Option<&[u8]>,
        broadcast: bool,
    ) {
        let Some(udp) = Udp::parse(payload, src, dst) else {
            self.stats.malformed = self.stats.malformed.wrapping_add(1);
            return;
        };
        if F::DHCPV4
            && udp.dst_port == dhcpv4::CLIENT_PORT
            && udp.src_port == dhcpv4::SERVER_PORT
            && let Some(index) = iface
            && let Some(client) = &mut self.ifaces[index].dhcp
        {
            let change = client.input(udp.payload, ctx.now);
            self.apply_dhcp(ctx, index, change);
            return;
        }
        if F::DHCPV6
            && udp.dst_port == dhcpv6::CLIENT_PORT
            && udp.src_port == dhcpv6::SERVER_PORT
            && let Some(index) = iface
            && let Some(client) = &mut self.ifaces[index].dhcp6
        {
            let change = client.input(udp.payload, ctx.now);
            self.apply_dhcp6(ctx, index, change);
            return;
        }
        let from = SocketAddr::new(src, udp.src_port);
        let Some(slot) = self.udp.iter_mut().find(|slot| {
            slot.open
                && slot.port == udp.dst_port
                && slot.local_ip.is_none_or(|ip| ip == dst || broadcast)
                && slot.remote.is_none_or(|remote| remote == from)
        }) else {
            self.stats.udp_no_socket = self.stats.udp_no_socket.wrapping_add(1);
            if !broadcast && let Some(packet) = packet {
                self.icmp_error(ctx, src, dst, packet, false);
            }
            return;
        };
        if !slot.rx.push(from, udp.payload) {
            self.stats.udp_queue_full = self.stats.udp_queue_full.wrapping_add(1);
        }
    }

    fn input_tcp(&mut self, ctx: &mut Ctx<'_, '_>, src: IpAddr, dst: IpAddr, payload: &[u8]) {
        let Some(segment) = Tcp::parse(payload, src, dst) else {
            self.stats.malformed = self.stats.malformed.wrapping_add(1);
            return;
        };
        if src.is_unspecified() || dst.is_unspecified() {
            return;
        }
        let from = SocketAddr::new(src, segment.src_port);
        let connection = self.tcp.iter().position(|slot| {
            slot.open
                && slot.port == segment.dst_port
                && slot.remote == Some(from)
                && slot.local_ip == Some(dst)
                && !matches!(slot.tcb.state(), TcpState::Closed | TcpState::Listen)
        });
        if let Some(index) = connection {
            if let Some(reset) = self.tcp[index].tcb.on_segment(&segment, ctx.now) {
                self.send_reset(ctx, src, dst, &segment, reset);
            }
            return;
        }
        let listener = self.tcp.iter().position(|slot| {
            slot.open
                && slot.port == segment.dst_port
                && slot.tcb.state() == TcpState::Listen
                && slot.local_ip.is_none_or(|ip| ip == dst)
        });
        let Some(listener) = listener else {
            self.stats.tcp_no_socket = self.stats.tcp_no_socket.wrapping_add(1);
            if let Some(reset) = tcp::reset_for(&segment) {
                self.send_reset(ctx, src, dst, &segment, reset);
            }
            return;
        };
        if segment.has(TCP_RST) {
            return;
        }
        if segment.has(TCP_ACK) {
            if let Some(reset) = tcp::reset_for(&segment) {
                self.send_reset(ctx, src, dst, &segment, reset);
            }
            return;
        }
        if !segment.has(TCP_SYN) {
            return;
        }
        // Whoever's sending these doesn't have to be real, and so what they can hold on to is limited
        // to the backlog, and for only as long as a half-open connection lasts.
        let waiting = self
            .tcp
            .iter()
            .filter(|slot| slot.open && slot.parent == Some(listener))
            .count();
        let Some(index) = self.free_tcp().filter(|_| waiting < self.tcp[listener].backlog) else {
            self.stats.tcp_refused_syn = self.stats.tcp_refused_syn.wrapping_add(1);
            return;
        };
        let iss = self.initial_sequence(dst, segment.dst_port, src, segment.src_port);
        let default_mss = if src.is_ipv4() {
            tcp::DEFAULT_MSS_V4
        } else {
            tcp::DEFAULT_MSS_V6
        };
        let our_mss = self.our_mss(src);
        let slot = &mut self.tcp[index];
        slot.open = true;
        slot.parent = Some(listener);
        slot.backlog = 0;
        slot.local_ip = Some(dst);
        slot.port = segment.dst_port;
        slot.remote = Some(from);
        slot.tcb.reset();
        slot.tcb.accept_syn(&segment, iss, our_mss, default_mss, ctx.now);
    }

    fn send_reset(&mut self, ctx: &mut Ctx<'_, '_>, src: IpAddr, dst: IpAddr, segment: &Tcp<'_>, reset: Reset) {
        let header = TcpWrite {
            src_port: segment.dst_port,
            dst_port: segment.src_port,
            seq: reset.seq,
            ack: reset.ack.unwrap_or(0),
            flags: if reset.ack.is_some() {
                TCP_RST | TCP_ACK
            } else {
                TCP_RST
            },
            window: 0,
            mss: None,
        };
        let Ok(route) = self.route(ctx, src, Some(dst)) else {
            return;
        };
        write_tcp(&mut ctx.tx[HEADROOM..HEADROOM + TCP_HEADER], &header, route.src, src);
        if self.transmit(ctx, route, src, PROTO_TCP, TCP_HEADER).is_ok() {
            self.stats.resets_sent = self.stats.resets_sent.wrapping_add(1);
        }
    }

    /// IGMP: only queries mean anything to a host. Reports from others are heard and ignored, as there's no
    /// suppression here.
    fn input_igmp(&mut self, ctx: &mut Ctx<'_, '_>, index: usize, dst: Ipv4Addr, payload: &[u8]) {
        let Some(query) = mcast::parse_igmp_query(payload, dst) else {
            return;
        };
        let random = self.random();
        self.groups[index].query(query, false, ctx.now, random, &Self::membership_settings());
    }

    fn input_icmpv4(&mut self, ctx: &mut Ctx<'_, '_>, src: IpAddr, dst: IpAddr, payload: &[u8], broadcast: bool) {
        let Some(icmp) = Icmp::parse_v4(payload) else {
            self.stats.malformed = self.stats.malformed.wrapping_add(1);
            return;
        };
        match icmp.kind {
            ICMP_ECHO_REQUEST if icmp.code == 0 => {
                // Not to broadcasts, or anyone could have the whole link answer whoever they like.
                if !broadcast {
                    self.answer_echo(ctx, src, dst, ICMP_ECHO_REPLY, &icmp);
                }
            }
            ICMP_ECHO_REPLY => self.echo_reply(src, &icmp, ctx.now),
            ICMP_UNREACHABLE if icmp.code == ICMP_FRAGMENTATION_NEEDED && !broadcast => {
                let mtu = u16::from_be_bytes([icmp.rest[2], icmp.rest[3]]);
                self.learn_path_mtu(icmp.payload, u32::from(mtu), ctx.now);
            }
            // The rest are hints this doesn't need: errors about things long gone, and redirects.
            _ => {}
        }
    }

    fn answer_echo(&mut self, ctx: &mut Ctx<'_, '_>, src: IpAddr, dst: IpAddr, kind: u8, icmp: &Icmp<'_>) {
        self.stats.echo_requests = self.stats.echo_requests.wrapping_add(1);
        let total = ICMP_HEADER + icmp.payload.len();
        if HEADROOM + total > ctx.tx.len() {
            return;
        }
        let Ok(route) = self.route(ctx, src, Some(dst)) else {
            return;
        };
        ctx.tx[HEADROOM + ICMP_HEADER..HEADROOM + total].copy_from_slice(icmp.payload);
        let out = &mut ctx.tx[HEADROOM..HEADROOM + total];
        let protocol = match (route.src, src) {
            (IpAddr::V6(from), IpAddr::V6(to)) => {
                write_icmp(out, kind, 0, icmp.rest, Some((from, to)));
                PROTO_ICMPV6
            }
            _ => {
                write_icmp(out, kind, 0, icmp.rest, None);
                PROTO_ICMP
            }
        };
        let _ = self.transmit(ctx, route, src, protocol, total);
    }

    fn echo_reply(&mut self, src: IpAddr, icmp: &Icmp<'_>, now: u64) {
        let id = u16::from_be_bytes([icmp.rest[0], icmp.rest[1]]);
        let seq = u16::from_be_bytes([icmp.rest[2], icmp.rest[3]]);
        for ping in &mut self.pings {
            if ping.state == PingState::Waiting
                && ping.target == src
                && ping.id == id
                && ping.seq == seq
                && icmp.payload.len() == ping.length
                && icmp
                    .payload
                    .iter()
                    .enumerate()
                    .all(|(at, &byte)| byte == Self::ping_pattern(id, at))
            {
                ping.state = PingState::Replied;
                ping.rtt = now.saturating_sub(ping.sent_at);
            }
        }
    }

    fn icmp_error(&mut self, ctx: &mut Ctx<'_, '_>, src: IpAddr, dst: IpAddr, packet: &[u8], protocol_problem: bool) {
        let quote = Self::quote_length(src, packet.len());
        ctx.tx[HEADROOM + ICMP_HEADER..HEADROOM + ICMP_HEADER + quote].copy_from_slice(&packet[..quote]);
        let (kind, code) = match (src, protocol_problem) {
            (IpAddr::V6(_), _) => (ICMPV6_UNREACHABLE, ICMPV6_PORT_UNREACHABLE),
            (IpAddr::V4(_), true) => (ICMP_UNREACHABLE, ICMP_PROTOCOL_UNREACHABLE),
            (IpAddr::V4(_), false) => (ICMP_UNREACHABLE, ICMP_PORT_UNREACHABLE),
        };
        self.send_icmp_error(ctx, src, dst, kind, code, [0; 4], quote);
    }

    /// How much of a packet an error about it quotes. RFC 1122: the header and 8 bytes. RFC 4443: as much as
    /// stays within the minimum MTU.
    fn quote_length(about: IpAddr, length: usize) -> usize {
        match about {
            IpAddr::V4(_) => length.min(IPV4_HEADER + 8),
            IpAddr::V6(_) => length.min(1280 - IPV6_HEADER - ICMP_HEADER),
        }
    }

    /// Sends an ICMP error of `kind` and `code` to `to`, from `from`, with `quote` bytes of what it's about
    /// already in `ctx.tx` after the ICMP header's place at `HEADROOM`. No more than 20 a second go.
    #[allow(clippy::too_many_arguments)]
    fn send_icmp_error(
        &mut self,
        ctx: &mut Ctx<'_, '_>,
        to: IpAddr,
        from: IpAddr,
        kind: u8,
        code: u8,
        rest: [u8; 4],
        quote: usize,
    ) {
        if self.icmp_errors_left == 0 {
            self.stats.icmp_errors_limited = self.stats.icmp_errors_limited.wrapping_add(1);
            return;
        }
        if to.is_unspecified() {
            return;
        }
        self.icmp_errors_left -= 1;
        let Ok(route) = self.route(ctx, to, Some(from)) else {
            return;
        };
        let total = ICMP_HEADER + quote;
        let out = &mut ctx.tx[HEADROOM..HEADROOM + total];
        let protocol = match (route.src, to) {
            (IpAddr::V6(from), IpAddr::V6(to)) => {
                write_icmp(out, kind, code, rest, Some((from, to)));
                PROTO_ICMPV6
            }
            _ => {
                write_icmp(out, kind, code, rest, None);
                PROTO_ICMP
            }
        };
        if self.transmit(ctx, route, to, protocol, total).is_ok() {
            self.stats.icmp_errors_sent = self.stats.icmp_errors_sent.wrapping_add(1);
        }
    }

    // Forwarding.

    fn forward_drop(&mut self) {
        self.stats.forward_dropped = self.stats.forward_dropped.wrapping_add(1);
    }

    /// Sends an ICMP error about the packet being forwarded, which is at `HEADROOM` in `ctx.tx`, from the
    /// address the router has on the interface it came in by, unless it's one no error is sent about.
    #[allow(clippy::too_many_arguments)]
    fn forward_error(
        &mut self,
        ctx: &mut Ctx<'_, '_>,
        index: usize,
        to: IpAddr,
        kind: u8,
        code: u8,
        rest: [u8; 4],
        length: usize,
    ) {
        let from = match to {
            IpAddr::V4(_) => {
                if forward::no_error_about(&ctx.tx[HEADROOM..HEADROOM + length]) {
                    return;
                }
                let Some(config) = self.ifaces[index].ipv4 else {
                    return;
                };
                IpAddr::V4(config.address)
            }
            IpAddr::V6(_) => {
                // RFC 4443 §2.4 e): never about an ICMPv6 error, which is one below 128.
                let packet = &ctx.tx[HEADROOM..HEADROOM + length];
                if packet[6] == PROTO_ICMPV6 && packet.get(IPV6_HEADER).is_none_or(|&kind| kind < 128) {
                    return;
                }
                let interface = &self.ifaces[index];
                let Some(address) = interface.global_v6().or(interface.link_local()) else {
                    return;
                };
                IpAddr::V6(address)
            }
        };
        let quote = Self::quote_length(to, length);
        ctx.tx.copy_within(HEADROOM..HEADROOM + quote, HEADROOM + ICMP_HEADER);
        self.send_icmp_error(ctx, to, from, kind, code, rest, quote);
    }

    /// An IPv4 packet that came in on `index` to an address of the router's on an interface it masquerades
    /// on: if it's an answer to a flow the NAT has, it goes back to whoever's inside, and this says so.
    fn nat_answer(&mut self, ctx: &mut Ctx<'_, '_>, index: usize, packet: &[u8]) -> bool {
        let length = packet.len();
        if HEADROOM + length > ctx.tx.len() {
            return false;
        }
        // A copy, as what isn't an answer is the router's own, and is taken in from where it is.
        ctx.tx[HEADROOM..HEADROOM + length].copy_from_slice(packet);
        if !self
            .nat
            .inbound(&mut ctx.tx[HEADROOM..HEADROOM + length], index as u8, ctx.now)
        {
            return false;
        }
        self.forward_staged_v4(ctx, index, length, true);
        true
    }

    /// Forwards an IPv4 packet that came in on `index` for somewhere else, as RFC 1812 says a router does.
    fn forward_v4(&mut self, ctx: &mut Ctx<'_, '_>, index: usize, packet: &[u8], translated: bool) {
        let length = packet.len();
        if HEADROOM + length > ctx.tx.len() {
            self.forward_drop();
            return;
        }
        ctx.tx[HEADROOM..HEADROOM + length].copy_from_slice(packet);
        self.forward_staged_v4(ctx, index, length, translated);
    }

    /// Forwards the IPv4 packet at `HEADROOM` in `ctx.tx`, which came in on `index`. `translated` is for one
    /// the NAT has already put the inside's address back in.
    fn forward_staged_v4(&mut self, ctx: &mut Ctx<'_, '_>, index: usize, length: usize, translated: bool) {
        let packet = &ctx.tx[HEADROOM..HEADROOM + length];
        let address = |at: usize| Ipv4Addr::new(packet[at], packet[at + 1], packet[at + 2], packet[at + 3]);
        let (src, dst, ttl) = (address(12), address(16), packet[8]);
        let dont_fragment = packet[6] & 0x40 != 0;
        // RFC 1812 §5.3.7 and RFC 3927: nothing from nowhere, nothing that's only for one link, nothing from
        // 240/4, which is reserved, and nothing that's anyone's broadcast. Loopback addresses from a device are
        // refused before this, as malformed.
        let directed_broadcast = self
            .ifaces
            .iter()
            .any(|i| i.ipv4.is_some_and(|c| c.prefix < 31 && c.broadcast() == dst));
        if src.is_unspecified()
            || src.is_link_local()
            || src.octets()[0] >= 240
            || dst.is_link_local()
            || dst.is_unspecified()
            || dst.is_broadcast()
            || directed_broadcast
        {
            self.forward_drop();
            return;
        }
        if ttl <= 1 {
            self.stats.ttl_exceeded = self.stats.ttl_exceeded.wrapping_add(1);
            self.forward_drop();
            self.forward_error(ctx, index, IpAddr::V4(src), ICMP_TIME_EXCEEDED, 0, [0; 4], length);
            return;
        }
        let Some((out, config, hop)) = self.next_hop_v4(dst) else {
            self.forward_drop();
            self.forward_error(
                ctx,
                index,
                IpAddr::V4(src),
                ICMP_UNREACHABLE,
                ICMP_NET_UNREACHABLE,
                [0; 4],
                length,
            );
            return;
        };
        let mtu = self.ifaces[out].mtu;
        if length > usize::from(mtu) {
            self.forward_drop();
            // Pieces aren't made of what's forwarded. RFC 1191: one that mustn't be cut up says how big it can be.
            if dont_fragment {
                let [high, low] = mtu.to_be_bytes();
                self.forward_error(
                    ctx,
                    index,
                    IpAddr::V4(src),
                    ICMP_UNREACHABLE,
                    ICMP_FRAGMENTATION_NEEDED,
                    [0, 0, high, low],
                    length,
                );
            }
            return;
        }
        if F::IPV4_NAT && !translated && self.ifaces[out].masquerade && out != index {
            let (udp, tcp) = (&self.udp, &self.tcp);
            let taken = |protocol: u8, port: u16| match protocol {
                PROTO_UDP => udp.iter().any(|slot| (slot.open || slot.draining) && slot.port == port),
                PROTO_TCP => tcp.iter().any(|slot| slot.open && slot.port == port),
                _ => false,
            };
            let outcome = self.nat.outbound(
                &mut ctx.tx[HEADROOM..HEADROOM + length],
                out as u8,
                config.address,
                ctx.now,
                taken,
            );
            if let Err(NatError::Untranslatable | NatError::Full) = outcome {
                self.forward_drop();
                return;
            }
        }
        let next = if self.ifaces[out].point_to_point {
            Next::PointToPoint { iface: out }
        } else {
            // Nothing waits for its neighbour to be found: the first of a flow to a new one is lost, as the
            // asking starts, and what comes after goes.
            match self.resolve_v4(ctx, out, config.address, hop) {
                Ok(mac) => Next::Ethernet { iface: out, mac },
                Err(_) => {
                    self.forward_drop();
                    return;
                }
            }
        };
        forward::decrement_ttl(&mut ctx.tx[HEADROOM..HEADROOM + length]);
        match self.deliver(ctx, next, ETHERTYPE_IPV4, HEADROOM, length) {
            Ok(()) => self.stats.forwarded = self.stats.forwarded.wrapping_add(1),
            Err(_) => self.forward_drop(),
        }
    }

    /// Forwards an IPv6 packet that came in on `index` for somewhere else, as RFC 8200 and RFC 4443 say.
    fn forward_v6(&mut self, ctx: &mut Ctx<'_, '_>, index: usize, packet: &[u8]) {
        let length = packet.len();
        if HEADROOM + length > ctx.tx.len() || length < IPV6_HEADER {
            self.forward_drop();
            return;
        }
        ctx.tx[HEADROOM..HEADROOM + length].copy_from_slice(packet);
        let address = |at: usize| {
            let mut octets = [0; 16];
            octets.copy_from_slice(&packet[at..at + 16]);
            Ipv6Addr::from(octets)
        };
        let (src, dst, hop_limit) = (address(8), address(24), packet[7]);
        // Link-local addresses never leave their link: RFC 4291 §2.5.6.
        if src.is_unspecified()
            || src.is_unicast_link_local()
            || dst.is_unicast_link_local()
            || dst.is_unspecified()
            || dst.is_multicast()
        {
            self.forward_drop();
            return;
        }
        if hop_limit <= 1 {
            self.stats.ttl_exceeded = self.stats.ttl_exceeded.wrapping_add(1);
            self.forward_drop();
            self.forward_error(ctx, index, IpAddr::V6(src), ICMPV6_TIME_EXCEEDED, 0, [0; 4], length);
            return;
        }
        let Some((out, hop)) = self.next_hop_v6(dst) else {
            self.forward_drop();
            self.forward_error(
                ctx,
                index,
                IpAddr::V6(src),
                ICMPV6_UNREACHABLE,
                ICMPV6_NO_ROUTE,
                [0; 4],
                length,
            );
            return;
        };
        let mtu = self.ifaces[out].mtu;
        if length > usize::from(mtu) {
            // RFC 8200 §5: routers never cut IPv6 up. RFC 4443 §3.2 says how big it can be.
            self.forward_drop();
            let rest = u32::from(mtu).to_be_bytes();
            self.forward_error(ctx, index, IpAddr::V6(src), ICMPV6_PACKET_TOO_BIG, 0, rest, length);
            return;
        }
        let next = if self.ifaces[out].point_to_point {
            Next::PointToPoint { iface: out }
        } else {
            let interface = &self.ifaces[out];
            let Some(source) = interface.link_local().or(interface.global_v6()) else {
                self.forward_drop();
                return;
            };
            match self.resolve_v6(ctx, out, source, hop) {
                Ok(mac) => Next::Ethernet { iface: out, mac },
                Err(_) => {
                    self.forward_drop();
                    return;
                }
            }
        };
        ctx.tx[HEADROOM + 7] = hop_limit - 1;
        match self.deliver(ctx, next, ETHERTYPE_IPV6, HEADROOM, length) {
            Ok(()) => self.stats.forwarded = self.stats.forwarded.wrapping_add(1),
            Err(_) => self.forward_drop(),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn input_icmpv6(
        &mut self,
        ctx: &mut Ctx<'_, '_>,
        iface: Option<usize>,
        src: Ipv6Addr,
        dst: Ipv6Addr,
        hop_limit: u8,
        payload: &[u8],
        multicast: bool,
    ) {
        let Some(icmp) = Icmp::parse_v6(payload, src, dst) else {
            self.stats.malformed = self.stats.malformed.wrapping_add(1);
            return;
        };
        match icmp.kind {
            ICMPV6_ECHO_REQUEST if icmp.code == 0 => {
                if !multicast {
                    self.answer_echo(ctx, IpAddr::V6(src), IpAddr::V6(dst), ICMPV6_ECHO_REPLY, &icmp);
                }
            }
            ICMPV6_ECHO_REPLY => self.echo_reply(IpAddr::V6(src), &icmp, ctx.now),
            ICMPV6_PACKET_TOO_BIG if !multicast => {
                self.learn_path_mtu(icmp.payload, u32::from_be_bytes(icmp.rest), ctx.now);
            }
            mcast::MLD_QUERY => {
                if let Some(index) = iface
                    && let Some(query) = mcast::parse_mld_query(payload, src, dst, hop_limit)
                {
                    let random = self.random();
                    self.groups[index].query(query, true, ctx.now, random, &Self::membership_settings());
                }
            }
            // RFC 4861: anything that's come through a router isn't to be believed, and a limit of 255
            // can only be from this link, as a router would have reduced it.
            NDP_NS | NDP_NA | NDP_RA if hop_limit == NDP_HOP_LIMIT && icmp.code == 0 => {
                if let Some(index) = iface {
                    match icmp.kind {
                        NDP_NS => self.input_ns(ctx, index, src, dst, &icmp),
                        NDP_NA => self.input_na(ctx, index, &icmp),
                        _ => self.input_ra(ctx, index, src, &icmp),
                    }
                }
            }
            _ => {}
        }
    }

    fn input_ns(&mut self, ctx: &mut Ctx<'_, '_>, index: usize, src: Ipv6Addr, dst: Ipv6Addr, icmp: &Icmp<'_>) {
        let Some(target) = icmp.payload.first_chunk::<16>().map(|octets| Ipv6Addr::from(*octets)) else {
            self.stats.malformed = self.stats.malformed.wrapping_add(1);
            return;
        };
        if target.is_multicast() {
            return;
        }
        let options = icmp.payload.get(16..).unwrap_or(&[]);
        let source_mac = ndp_option_mac(options, NDP_OPT_SOURCE_MAC);
        if src.is_unspecified() {
            // RFC 4861 §7.1.1: only for duplicate address detection, so only to a solicited-node address.
            if source_mac.is_some() || !dst.is_multicast() {
                return;
            }
            if let Some(slot) = self.ifaces[index].v6_slot(target)
                && matches!(self.ifaces[index].v6[slot].state, V6State::Tentative { .. })
            {
                self.ifaces[index].v6[slot].state = V6State::Duplicate;
                ctx.addresses_changed = true;
                return;
            }
        }
        if !self.ifaces[index].has_v6(target) {
            return;
        }
        if let Some(mac) = source_mac
            && mac[0] & 1 == 0
            && !src.is_unspecified()
        {
            self.ndp.learn((index as u8, src), mac, ctx.now);
        }
        // Answering a question: for someone who's still looking for its own address, to everyone.
        let mine = self.ifaces[index].mac;
        let (to, to_mac, solicited) = if src.is_unspecified() {
            (ALL_NODES, ipv6_multicast_mac(ALL_NODES), 0)
        } else {
            let Some(mac) = source_mac.or_else(|| self.ndp.peek((index as u8, src))) else {
                return;
            };
            (src, mac, 0x40)
        };
        let mut option = [NDP_OPT_TARGET_MAC, 1, 0, 0, 0, 0, 0, 0];
        option[2..].copy_from_slice(&mine);
        let rest = [solicited | 0x20, 0, 0, 0];
        self.send_ndp(ctx, index, target, to, to_mac, NDP_NA, rest, &target.octets(), &option);
    }

    fn input_na(&mut self, ctx: &mut Ctx<'_, '_>, index: usize, icmp: &Icmp<'_>) {
        let Some(target) = icmp.payload.first_chunk::<16>().map(|octets| Ipv6Addr::from(*octets)) else {
            self.stats.malformed = self.stats.malformed.wrapping_add(1);
            return;
        };
        if target.is_multicast() {
            return;
        }
        if let Some(slot) = self.ifaces[index].v6_slot(target) {
            // Someone else has this.
            if matches!(self.ifaces[index].v6[slot].state, V6State::Tentative { .. }) {
                self.ifaces[index].v6[slot].state = V6State::Duplicate;
                ctx.addresses_changed = true;
            }
            return;
        }
        let options = icmp.payload.get(16..).unwrap_or(&[]);
        if let Some(mac) = ndp_option_mac(options, NDP_OPT_TARGET_MAC)
            && mac[0] & 1 == 0
        {
            self.ndp.update((index as u8, target), mac, ctx.now);
        }
    }

    fn input_ra(&mut self, ctx: &mut Ctx<'_, '_>, index: usize, src: Ipv6Addr, icmp: &Icmp<'_>) {
        // RFC 4861 §6.1.2: it has to be from a link-local address.
        if !src.is_unicast_link_local() {
            return;
        }
        if icmp.payload.len() < 8 {
            self.stats.malformed = self.stats.malformed.wrapping_add(1);
            return;
        }
        let lifetime = u16::from_be_bytes([icmp.rest[2], icmp.rest[3]]);
        let now = ctx.now;
        let options = &icmp.payload[8..];
        if let Some(mac) = ndp_option_mac(options, NDP_OPT_SOURCE_MAC)
            && mac[0] & 1 == 0
        {
            self.ndp.learn((index as u8, src), mac, now);
        }
        self.note_router(index, src, lifetime, now);
        let mut rest = options;
        let mine = self.ifaces[index].mac;
        while let [kind, units, ..] = *rest {
            let length = usize::from(units) * 8;
            let Some(option) = rest.get(..length).filter(|_| length > 0) else {
                return;
            };
            match kind {
                NDP_OPT_PREFIX if length == 32 => self.note_prefix(index, option, mine, now),
                NDP_OPT_DNS if length >= 24 => {
                    if let Some(octets) = option.get(8..24).and_then(|bytes| bytes.first_chunk::<16>()) {
                        self.ifaces[index].v6_dns = Some(Ipv6Addr::from(*octets));
                    }
                }
                _ => {}
            }
            rest = &rest[length..];
        }
    }

    fn note_router(&mut self, index: usize, src: Ipv6Addr, lifetime: u16, now: u64) {
        let routers = &mut self.ifaces[index].routers;
        let found = routers
            .iter()
            .position(|r| r.is_some_and(|router| router.address == src));
        if lifetime == 0 {
            if let Some(slot) = found {
                routers[slot] = None;
            }
            return;
        }
        let router = V6Router {
            address: src,
            until: now + u64::from(lifetime) * 1000,
        };
        if let Some(slot) = found.or_else(|| routers.iter().position(Option::is_none)) {
            routers[slot] = Some(router);
        }
    }

    fn note_prefix(&mut self, index: usize, option: &[u8], mac: [u8; 6], now: u64) {
        let prefix_length = option[2];
        let flags = option[3];
        let valid = u32::from_be_bytes([option[4], option[5], option[6], option[7]]);
        let preferred = u32::from_be_bytes([option[8], option[9], option[10], option[11]]);
        // RFC 4862 §5.5.3: autonomous, not link-local, and a lifetime that makes sense.
        if flags & 0x40 == 0 || prefix_length != 64 || preferred > valid {
            return;
        }
        let Some(octets) = option[16..24].first_chunk::<8>() else {
            return;
        };
        if octets[0] == 0xfe && octets[1] & 0xc0 == 0x80 {
            return;
        }
        let address = with_interface_id(*octets, mac);
        let until = if valid == u32::MAX {
            u64::MAX
        } else {
            now + u64::from(valid) * 1000
        };
        if let Some(slot) = self.ifaces[index].v6_slot(address) {
            // §5.5.3 e): a known prefix can't be cut below two hours by someone who isn't authenticated.
            let current = self.ifaces[index].v6[slot].valid_until;
            let floor = now + 2 * 3600 * 1000;
            self.ifaces[index].v6[slot].valid_until = if until > floor || until > current {
                until
            } else {
                current.min(floor)
            };
        } else if valid != 0 {
            self.add_v6_address(index, address, prefix_length, until, now);
        }
    }
}

impl<
    F: Features,
    const IFACES: usize,
    const TCPS: usize,
    const TCP_TX: usize,
    const TCP_RX: usize,
    const UDPS: usize,
    const UDP_BUF: usize,
    const NEIGHBOURS: usize,
    const FRAG_SLOTS: usize,
    const FRAG_SIZE: usize,
    const LOOP_BYTES: usize,
    const GROUPS: usize,
    const ROUTES: usize,
    const FLOWS: usize,
    const FDB: usize,
    const PACKETS: usize,
    const PMTUS: usize,
> Default
    for Stack<
        F,
        IFACES,
        TCPS,
        TCP_TX,
        TCP_RX,
        UDPS,
        UDP_BUF,
        NEIGHBOURS,
        FRAG_SLOTS,
        FRAG_SIZE,
        LOOP_BYTES,
        GROUPS,
        ROUTES,
        FLOWS,
        FDB,
        PACKETS,
        PMTUS,
    >
{
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod forward_tests;
