//! The network stack, after Zephyr's `subsys/net`: `kcore::net::stack` behind a mutex, and a thread that
//! runs it. Everything that decides anything is in kcore, where it's tested on the host. What's here is
//! holding it, waiting, and turning Kconfig into a type.
//!
//! ```ignore
//! let interface = hermes::net::attach("eth0")?;
//! interface.start_dhcp()?;
//! interface.wait_for_ipv4(Timeout::from_millis(5000))?;
//! let mut stream = hermes::net::socket::TcpStream::connect(server, Timeout::Forever)?;
//! stream.write_all(b"hello", Timeout::Forever)?;
//! ```
//!
//! **The thread is the only one that touches devices.** Socket calls change what's in the sockets, and then
//! wake it. It polls devices, since the virtio driver can't yet do otherwise, every
//! `CONFIG_NET_POLL_INTERVAL_MS`, or when told there's something to do.
//!
//! **A flood can't take the CPU.** It takes `CONFIG_NET_RX_BUDGET` frames from each device each time round.
//! If there might be more, it sleeps for longer than it was just busy, however it's been kept waiting,
//! so that everything else gets at least half of the time, whatever its priority. If frames go on
//! arriving faster than that, a device's queue fills up and the rest are lost, as they should be.

use crate::sync::{Event, Locked, Semaphore};
use crate::thread;
use crate::time::{self, Timeout};
use core::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use core::sync::atomic::{AtomicBool, Ordering};
#[cfg(not(target_has_atomic = "ptr"))]
use hermes_arch_api::atomic::*;
use hermes_drivers::ethernet::{self, Ethernet, EthernetError};
#[cfg(CONFIG_NET_DHCPV6)]
pub use hermes_kcore::net::dhcpv6::{Lease as Dhcpv6Lease, State as Dhcpv6State, Wanted as Dhcpv6Wanted};
use hermes_kcore::net::stack::{Buffers, Features, Link, LinkError, MAX_FRAME, Readiness, Stack};
pub use hermes_kcore::net::stack::{Ipv4Config, SocketError, Stats};

#[cfg(CONFIG_COAP)]
pub mod coap;
#[cfg(CONFIG_DNS_RESOLVER)]
pub mod dns;
#[cfg(CONFIG_NET_SOCKETS_ENABLE_DTLS)]
pub mod dtls;
#[cfg(any(CONFIG_HTTP_CLIENT, CONFIG_HTTP_SERVER))]
pub mod http;
#[cfg(any(CONFIG_HTTP_SERVER_VERSION_2, CONFIG_HTTP2_CLIENT))]
pub mod http2;
#[cfg(CONFIG_NET_L2_IEEE802154)]
pub mod ieee802154;
#[cfg(CONFIG_LWM2M)]
pub mod lwm2m;
#[cfg(CONFIG_MDNS_RESPONDER)]
pub mod mdns;
#[cfg(CONFIG_NET_MGMT_EVENT)]
pub mod mgmt;
#[cfg(CONFIG_MODBUS)]
pub mod modbus;
#[cfg(CONFIG_MQTT_LIB)]
pub mod mqtt;
#[cfg(CONFIG_NET_PPP)]
pub mod ppp;
#[cfg(CONFIG_SNTP)]
pub mod sntp;
#[cfg(CONFIG_NET_SOCKETS)]
pub mod socket;
#[cfg(all(CONFIG_NET_SOCKETS, CONFIG_NET_TCP))]
pub mod stream;
#[cfg(CONFIG_TFTP_LIB)]
pub mod tftp;
#[cfg(CONFIG_NET_L2_THREAD)]
pub mod thread_native;
#[cfg(CONFIG_NET_TLS)]
pub mod tls;
#[cfg(CONFIG_TLS_CREDENTIALS)]
pub mod tls_credentials;
#[cfg(CONFIG_WEBSOCKET_CLIENT)]
pub mod websocket;
#[cfg(CONFIG_WIREGUARD)]
pub mod wireguard;

struct Configured;

impl Features for Configured {
    const IPV4: bool = cfg!(CONFIG_NET_IPV4);
    const IPV6: bool = cfg!(CONFIG_NET_IPV6);
    const UDP: bool = cfg!(CONFIG_NET_UDP);
    const TCP: bool = cfg!(CONFIG_NET_TCP);
    const LOOPBACK: bool = cfg!(CONFIG_NET_LOOPBACK);
    const DHCPV4: bool = cfg!(CONFIG_NET_DHCPV4);
    const IPV4_FRAGMENT: bool = cfg!(CONFIG_NET_IPV4_FRAGMENT);
    const IPV6_FRAGMENT: bool = cfg!(CONFIG_NET_IPV6_FRAGMENT);
    const IPV6_DAD: bool = cfg!(CONFIG_NET_IPV6_DAD);
    const IGMP: bool = cfg!(CONFIG_NET_IPV4_IGMP);
    const IGMPV3: bool = cfg!(CONFIG_NET_IPV4_IGMPV3);
    const IGMP_ROBUSTNESS: u8 = membership::IGMP_ROBUSTNESS;
    const MLD: bool = cfg!(CONFIG_NET_IPV6_MLD);
    const MLD_V1_COMPAT: bool = cfg!(CONFIG_NET_IPV6_MLD_V1_COMPAT);
    const MLD_ROBUSTNESS: u8 = membership::MLD_ROBUSTNESS;
    const DHCPV6: bool = cfg!(CONFIG_NET_DHCPV6);
    const IPV4_ROUTE: bool = cfg!(CONFIG_NET_IPV4_ROUTE);
    const IPV6_ROUTE: bool = cfg!(CONFIG_NET_IPV6_ROUTE);
    const IPV4_FORWARDING: bool = cfg!(CONFIG_NET_IPV4_FORWARDING);
    const IPV6_FORWARDING: bool = cfg!(CONFIG_NET_IPV6_FORWARDING);
    const IPV4_NAT: bool = cfg!(CONFIG_NET_IPV4_NAT);
    const VLAN: bool = cfg!(CONFIG_NET_VLAN);
    const BRIDGE: bool = cfg!(CONFIG_NET_ETHERNET_BRIDGE);
    const BRIDGE_AGEING_MS: u64 = routing::AGEING_MS;
    const PACKET: bool = cfg!(CONFIG_NET_SOCKETS_PACKET);
    const CAPTURE: bool = cfg!(CONFIG_NET_CAPTURE);
    const IPV4_PMTU: bool = cfg!(CONFIG_NET_IPV4_PMTU);
    const IPV6_PMTU: bool = cfg!(CONFIG_NET_IPV6_PMTU);
}

#[cfg(CONFIG_NET_SOCKETS_PACKET)]
const PACKETS: usize = hermes_config::NET_SOCKETS_PACKET_COUNT as usize;
#[cfg(not(CONFIG_NET_SOCKETS_PACKET))]
const PACKETS: usize = 0;

/// How many routes of each version, and flows through the NAT: none without them.
mod routing {
    #[cfg(CONFIG_NET_IPV4_ROUTE)]
    const V4: usize = hermes_config::NET_IPV4_MAX_ROUTES as usize;
    #[cfg(not(CONFIG_NET_IPV4_ROUTE))]
    const V4: usize = 0;
    #[cfg(CONFIG_NET_IPV6_ROUTE)]
    const V6: usize = hermes_config::NET_IPV6_MAX_ROUTES as usize;
    #[cfg(not(CONFIG_NET_IPV6_ROUTE))]
    const V6: usize = 0;
    pub const ROUTES: usize = V4 + V6;
    #[cfg(CONFIG_NET_IPV4_NAT)]
    pub const FLOWS: usize = hermes_config::NET_IPV4_CONN_TRACK_MAX_NUM as usize;
    #[cfg(not(CONFIG_NET_IPV4_NAT))]
    pub const FLOWS: usize = 0;
    #[cfg(CONFIG_NET_ETHERNET_BRIDGE)]
    pub const FDB: usize = hermes_config::NET_ETHERNET_BRIDGE_FDB_MAX_ENTRIES as usize;
    #[cfg(not(CONFIG_NET_ETHERNET_BRIDGE))]
    pub const FDB: usize = 0;
    #[cfg(CONFIG_NET_ETHERNET_BRIDGE)]
    pub const AGEING_MS: u64 = hermes_config::NET_ETHERNET_BRIDGE_FDB_AGEING_TIME as u64 * 1000;
    #[cfg(not(CONFIG_NET_ETHERNET_BRIDGE))]
    pub const AGEING_MS: u64 = 0;
    #[cfg(CONFIG_NET_IPV4_PMTU)]
    const PMTU_V4: usize = hermes_config::NET_IPV4_PMTU_DESTINATION_CACHE_ENTRIES as usize;
    #[cfg(not(CONFIG_NET_IPV4_PMTU))]
    const PMTU_V4: usize = 0;
    #[cfg(CONFIG_NET_IPV6_PMTU)]
    const PMTU_V6: usize = hermes_config::NET_IPV6_PMTU_DESTINATION_CACHE_ENTRIES as usize;
    #[cfg(not(CONFIG_NET_IPV6_PMTU))]
    const PMTU_V6: usize = 0;
    /// Destinations whose path MTU is known, of both versions together.
    pub const PMTUS: usize = PMTU_V4 + PMTU_V6;
}

/// How many groups an interface can be in, and how often a change is told.
mod membership {
    #[cfg(CONFIG_NET_IPV4)]
    const V4: usize = hermes_config::NET_IF_MCAST_IPV4_ADDR_COUNT as usize;
    #[cfg(not(CONFIG_NET_IPV4))]
    const V4: usize = 0;
    #[cfg(CONFIG_NET_IPV6)]
    const V6: usize = hermes_config::NET_IF_MCAST_IPV6_ADDR_COUNT as usize;
    #[cfg(not(CONFIG_NET_IPV6))]
    const V6: usize = 0;
    pub const GROUPS: usize = V4 + V6;
    #[cfg(CONFIG_NET_IPV4_IGMP)]
    pub const IGMP_ROBUSTNESS: u8 = hermes_config::NET_IPV4_IGMP_ROBUSTNESS as u8;
    #[cfg(not(CONFIG_NET_IPV4_IGMP))]
    pub const IGMP_ROBUSTNESS: u8 = 0;
    #[cfg(CONFIG_NET_IPV6_MLD)]
    pub const MLD_ROBUSTNESS: u8 = hermes_config::NET_IPV6_MLD_ROBUSTNESS as u8;
    #[cfg(not(CONFIG_NET_IPV6_MLD))]
    pub const MLD_ROBUSTNESS: u8 = 0;
}

const IFACES: usize = hermes_config::NET_IF_MAX_COUNT as usize;
const NEIGHBOURS: usize = hermes_config::NET_NEIGHBOR_TABLE_SIZE as usize;
const CONTEXTS: usize = hermes_config::NET_MAX_CONTEXTS as usize;

#[cfg(CONFIG_NET_TCP)]
mod tcp_sizes {
    pub const SOCKETS: usize = super::CONTEXTS;
    pub const TX: usize = hermes_config::NET_TCP_MAX_SEND_WINDOW_SIZE as usize;
    pub const RX: usize = hermes_config::NET_TCP_MAX_RECV_WINDOW_SIZE as usize;
}
#[cfg(not(CONFIG_NET_TCP))]
mod tcp_sizes {
    pub const SOCKETS: usize = 0;
    pub const TX: usize = 0;
    pub const RX: usize = 0;
}

#[cfg(CONFIG_NET_UDP)]
mod udp_sizes {
    pub const SOCKETS: usize = super::CONTEXTS;
    pub const QUEUE: usize = hermes_config::NET_UDP_QUEUE_SIZE as usize;
}
#[cfg(not(CONFIG_NET_UDP))]
mod udp_sizes {
    pub const SOCKETS: usize = 0;
    pub const QUEUE: usize = 0;
}

#[cfg(any(CONFIG_NET_IPV4_FRAGMENT, CONFIG_NET_IPV6_FRAGMENT))]
mod fragment_sizes {
    pub const SLOTS: usize = hermes_config::NET_FRAGMENT_MAX_COUNT as usize;
    pub const SIZE: usize = hermes_config::NET_FRAGMENT_MAX_SIZE as usize;
}
#[cfg(not(any(CONFIG_NET_IPV4_FRAGMENT, CONFIG_NET_IPV6_FRAGMENT)))]
mod fragment_sizes {
    pub const SLOTS: usize = 0;
    pub const SIZE: usize = 0;
}

#[cfg(CONFIG_NET_LOOPBACK)]
const LOOP_BYTES: usize = hermes_config::NET_LOOPBACK_QUEUE_SIZE as usize;
#[cfg(not(CONFIG_NET_LOOPBACK))]
const LOOP_BYTES: usize = 0;

type NetStack = Stack<
    Configured,
    IFACES,
    { tcp_sizes::SOCKETS },
    { tcp_sizes::TX },
    { tcp_sizes::RX },
    { udp_sizes::SOCKETS },
    { udp_sizes::QUEUE },
    NEIGHBOURS,
    { fragment_sizes::SLOTS },
    { fragment_sizes::SIZE },
    LOOP_BYTES,
    { membership::GROUPS },
    { routing::ROUTES },
    { routing::FLOWS },
    { routing::FDB },
    PACKETS,
    { routing::PMTUS },
>;

const TX_BUFFER: usize = NetStack::TX_BUFFER;
const FILTER: usize = NetStack::MULTICAST_MACS;

/// What a device's multicast filter was last set to, so that it's only set again when that changes.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Filter {
    macs: [[u8; 6]; FILTER],
    count: usize,
}

const NO_FILTER: Option<Filter> = None;
const SOCKET_EVENTS: usize = tcp_sizes::SOCKETS + udp_sizes::SOCKETS + PACKETS;

struct Shared {
    stack: NetStack,
    links: [Option<&'static dyn Ethernet>; IFACES],
    rx: [u8; MAX_FRAME],
    tx: [u8; TX_BUFFER],
    reassembly: [u8; fragment_sizes::SIZE],
    /// What each socket's event has been told, so that it isn't told again.
    told: [u8; SOCKET_EVENTS],
    /// Whether all the interfaces there are have devices to look at.
    polled: bool,
    /// Each device's multicast filter, once it's been set.
    filters: [Option<Filter>; IFACES],
}

static SHARED: Locked<Shared> = Locked::new(Shared {
    stack: NetStack::new(),
    links: [None; IFACES],
    rx: [0; MAX_FRAME],
    tx: [0; TX_BUFFER],
    reassembly: [0; fragment_sizes::SIZE],
    told: [0; SOCKET_EVENTS],
    polled: false,
    filters: [NO_FILTER; IFACES],
});

/// Tells the thread there's something to do. It only needs to know once.
static KICK: Semaphore = Semaphore::new(0, 1);
static STARTED: AtomicBool = AtomicBool::new(false);

/// Each socket's readiness, for anyone to wait on, or to poll along with other things: by socket number,
/// TCP first. See [`READABLE`] and the rest.
#[allow(clippy::declare_interior_mutable_const)]
const NEW_EVENT: Event = Event::new();
static EVENTS: [Event; SOCKET_EVENTS] = [NEW_EVENT; SOCKET_EVENTS];

/// In a socket's event, for there being something to read, or to accept, or the end of the stream.
pub const READABLE: u32 = 1;
/// In a socket's event, for there being room to write.
pub const WRITABLE: u32 = 2;
/// In a socket's event, for something having gone wrong.
pub const FAILED: u32 = 4;

fn bits(readiness: Readiness) -> u8 {
    u8::from(readiness.readable) | u8::from(readiness.writable) << 1 | u8::from(readiness.failed) << 2
}

/// Makes every socket's event say what's so. Called with the stack locked, so a thread that's found
/// nothing to read can't then miss being told otherwise.
// With no TCP there are no TCP sockets, and the first comparison is always false.
#[allow(clippy::absurd_extreme_comparisons)]
fn refresh(shared: &mut Shared) {
    for (index, event) in EVENTS.iter().enumerate() {
        let readiness = if index < tcp_sizes::SOCKETS {
            shared.stack.tcp_readiness(hermes_kcore::net::stack::TcpHandle(index))
        } else if index < tcp_sizes::SOCKETS + udp_sizes::SOCKETS {
            shared
                .stack
                .udp_readiness(hermes_kcore::net::stack::UdpHandle(index - tcp_sizes::SOCKETS))
        } else {
            let handle = hermes_kcore::net::stack::PacketHandle(index - tcp_sizes::SOCKETS - udp_sizes::SOCKETS);
            shared.stack.packet_readiness(handle)
        };
        let now = bits(readiness);
        if now != shared.told[index] {
            shared.told[index] = now;
            event.set_masked(u32::from(now), READABLE | WRITABLE | FAILED);
        }
    }
}

struct DeviceLink(&'static dyn Ethernet);

impl Link for DeviceLink {
    fn send(&mut self, frame: &[u8]) -> Result<(), LinkError> {
        self.0.send(frame).map_err(link_error)
    }

    fn receive(&mut self, buffer: &mut [u8]) -> Result<Option<usize>, LinkError> {
        match self.0.receive(buffer) {
            // Longer than a frame can be, so it's no loss, and there's no point in stopping for it.
            Err(EthernetError::TooSmall) => Ok(Some(0)),
            other => other.map_err(link_error),
        }
    }
}

fn link_error(error: EthernetError) -> LinkError {
    match error {
        EthernetError::Busy => LinkError::Busy,
        EthernetError::BadLength | EthernetError::TooSmall => LinkError::BadFrame,
        EthernetError::Failed => LinkError::Failed,
    }
}

fn lock() -> crate::sync::LockedGuard<Shared> {
    // Nothing here takes this twice, and with no timeout that's all that can fail.
    match SHARED.lock(Timeout::Forever) {
        Ok(guard) => guard,
        Err(error) => panic!("the network stack's lock: {error:?}"),
    }
}

fn now_ms() -> u64 {
    time::uptime_millis()
}

fn run_once() -> hermes_kcore::net::stack::PollReport {
    let mut guard = lock();
    let shared = &mut *guard;
    let mut devices: [Option<DeviceLink>; IFACES] = core::array::from_fn(|i| shared.links[i].map(DeviceLink));
    let mut links: [Option<&mut dyn Link>; IFACES] = [const { None }; IFACES];
    for (link, device) in links.iter_mut().zip(devices.iter_mut()) {
        *link = device.as_mut().map(|device| device as &mut dyn Link);
    }
    let mut buffers = Buffers {
        rx: &mut shared.rx,
        tx: &mut shared.tx,
        reassembly: &mut shared.reassembly,
    };
    let report = shared.stack.poll(
        now_ms(),
        &mut links,
        &mut buffers,
        hermes_config::NET_RX_BUDGET as usize,
    );
    refresh(shared);
    update_filters(shared);
    #[cfg(CONFIG_NET_MGMT_EVENT)]
    mgmt::update(&shared.stack);
    report
}

/// Tells each device what groups its interface is in now, if that's changed, so that it can let in those
/// multicast frames alone. A device that's busy is told next time round.
fn update_filters(shared: &mut Shared) {
    for index in 0..IFACES {
        let Some(device) = shared.links[index] else {
            continue;
        };
        let mut filter = Filter {
            macs: [[0; 6]; FILTER],
            count: 0,
        };
        let Some(count) = shared.stack.multicast_macs(index, &mut filter.macs) else {
            continue;
        };
        filter.count = count;
        if shared.filters[index] == Some(filter) {
            continue;
        }
        // A device with VLANs on it lets in every group, as its VLANs' interfaces have groups of their own.
        // A bridge's port lets in every group, as which groups the far side's hosts are in isn't known here.
        let everything = shared.stack.has_vlans(index) || shared.stack.is_bridge_port(index);
        let groups = if everything { None } else { Some(&filter.macs[..count]) };
        if device.set_multicast_filter(groups).is_ok() {
            shared.filters[index] = Some(filter);
        }
    }
}

/// How many times round it goes for what it's only just looped back to itself, before anyone else gets a
/// look in. Enough to get a loopback conversation along.
const MAX_ROUNDS_WITHOUT_REST: u32 = 8;

fn net_thread() {
    let mut rounds = 0;
    loop {
        let started = time::now();
        let report = run_once();
        let finished = time::now();
        if report.more || report.blocked {
            // Asleep for longer than it was just busy, measured in whole ticks. The extra tick is as this
            // can be asleep for less than one by starting just before a tick.
            rounds = 0;
            thread::sleep_ticks((finished - started) + 2);
            continue;
        }
        let waiting = lock().stack.has_work();
        if waiting {
            rounds += 1;
            if rounds < MAX_ROUNDS_WITHOUT_REST {
                thread::yield_now();
            } else {
                rounds = 0;
                thread::sleep_ticks(2);
            }
            continue;
        }
        rounds = 0;
        let _ = KICK.take(next_wait());
    }
}

/// How long to wait for someone to say there's something to do.
fn next_wait() -> Timeout {
    let guard = lock();
    if guard.polled {
        return Timeout::from_millis(u64::from(hermes_config::NET_POLL_INTERVAL_MS));
    }
    // Only loopback, so nothing can happen by itself until the next timer.
    match guard.stack.next_deadline() {
        Some(at) => Timeout::from_millis(at.saturating_sub(now_ms()).max(1)),
        None => Timeout::Forever,
    }
}

crate::thread!(
    NET_THREAD,
    stack = hermes_config::NET_RX_STACK_SIZE as usize,
    priority = hermes_config::NET_THREAD_PRIORITY as hermes_kcore::Priority,
    net_thread
);

/// Starts the stack's thread, if that's not been done. Anything that needs it does this.
pub fn start() {
    if STARTED.swap(true, Ordering::AcqRel) {
        return;
    }
    let mut secret = [0; 16];
    crate::random::fill(&mut secret);
    let (first, second) = secret.split_at(8);
    let as_word = |bytes: &[u8]| {
        let mut word = [0; 8];
        word.copy_from_slice(bytes);
        u64::from_le_bytes(word)
    };
    lock().stack.set_secret([as_word(first), as_word(second)]);
    NET_THREAD.start();
}

/// Wakes the thread, as something's happened that it should see.
pub(crate) fn kick() {
    KICK.give();
}

/// Runs something with the stack locked, then makes sure that the events are right and the thread knows.
fn with_stack<T>(action: impl FnOnce(&mut NetStack) -> T) -> T {
    let mut guard = lock();
    let shared = &mut *guard;
    let result = action(&mut shared.stack);
    refresh(shared);
    drop(guard);
    kick();
    result
}

/// A network interface.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Interface(usize);

/// The interface that was added this many before the last, if it's there: the first is 0.
pub fn interface(index: usize) -> Option<Interface> {
    lock().links.get(index).copied().flatten().map(|_| Interface(index))
}

/// Why an interface couldn't be set up.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum InterfaceError {
    /// There's no device by that name, or it isn't a network interface, or it's not ready.
    NoDevice,
    /// `CONFIG_NET_IF_MAX_COUNT` of them already.
    TooMany,
}

/// Adds a network interface by its device's label.
pub fn attach(label: &str) -> Result<Interface, InterfaceError> {
    let device = crate::device::get(label).ok_or(InterfaceError::NoDevice)?;
    if !device.is_ready() {
        return Err(InterfaceError::NoDevice);
    }
    attach_device(ethernet::of(device).ok_or(InterfaceError::NoDevice)?)
}

/// What a device with an interrupt is given to call when frames may have come, so that they're taken then
/// rather than at the next look.
static WAKE: fn() = kick;

/// Adds a network interface given anything that behaves like one, which a test can provide.
pub fn attach_device(device: &'static dyn Ethernet) -> Result<Interface, InterfaceError> {
    start();
    device.set_wake(&WAKE);
    let index = with_stack_shared(|shared| {
        let index = shared.stack.add_interface(device.mac_address(), now_ms())?;
        shared.links[index] = Some(device);
        shared.polled = true;
        Some(index)
    });
    index.map(Interface).ok_or(InterfaceError::TooMany)
}

/// Adds a point-to-point interface, such as PPP's, whose device sends and receives IPv4 packets with nothing
/// in front of them: everything routed to it goes to the one other end, with nothing to resolve.
#[cfg(CONFIG_NET_L2_PPP)]
pub fn attach_point_to_point(device: &'static dyn Ethernet) -> Result<Interface, InterfaceError> {
    start();
    let index = with_stack_shared(|shared| {
        let index = shared.stack.add_point_to_point()?;
        shared.links[index] = Some(device);
        shared.polled = true;
        Some(index)
    });
    index.map(Interface).ok_or(InterfaceError::TooMany)
}

/// Adds an interface such as 6LoWPAN's, whose device sends and receives IPv6 packets with nothing in front
/// and works out itself where each goes on its link: there's nothing to resolve, and no neighbour discovery.
/// It starts with `link_local`.
#[cfg(CONFIG_NET_L2_IEEE802154)]
pub fn attach_ip_interface(device: &'static dyn Ethernet, link_local: Ipv6Addr) -> Result<Interface, InterfaceError> {
    start();
    let index = with_stack_shared(|shared| {
        let index = shared.stack.add_ip_interface(link_local)?;
        shared.links[index] = Some(device);
        shared.polled = true;
        Some(index)
    });
    index.map(Interface).ok_or(InterfaceError::TooMany)
}

fn with_stack_shared<T>(action: impl FnOnce(&mut Shared) -> T) -> T {
    let mut guard = lock();
    let result = action(&mut guard);
    drop(guard);
    kick();
    result
}

impl Interface {
    /// Its Ethernet address.
    pub fn mac(self) -> [u8; 6] {
        let shared = lock();
        match shared.links[self.0] {
            Some(device) => device.mac_address(),
            // A VLAN's, whose device is its parent's.
            None => shared.stack.mac(self.0).unwrap_or([0; 6]),
        }
    }

    /// Adds an interface for a virtual LAN on this one's device, tagged `vid`, as `net_eth_vlan_enable` does.
    #[cfg(CONFIG_NET_VLAN)]
    pub fn add_vlan(self, vid: u16) -> Result<Interface, SocketError> {
        with_stack(|stack| stack.add_vlan(self.0, vid, now_ms())).map(Interface)
    }

    /// Makes `port` a port of this bridge, as `eth_bridge_iface_add` does: everything it takes in is the
    /// bridge's to forward, and it has no addresses of its own.
    #[cfg(CONFIG_NET_ETHERNET_BRIDGE)]
    pub fn bridge_add_port(self, port: Interface) -> Result<(), SocketError> {
        with_stack(|stack| stack.bridge_add_port(self.0, port.0))
    }

    /// Its VLAN's tag, if it's a VLAN's interface.
    #[cfg(CONFIG_NET_VLAN)]
    pub fn vlan(self) -> Option<u16> {
        lock().stack.vlan(self.0)
    }

    /// Sets its IPv4 configuration, or takes it away.
    pub fn set_ipv4(self, config: Option<Ipv4Config>) -> Result<(), SocketError> {
        with_stack(|stack| stack.set_ipv4(self.0, config))
    }

    /// Its IPv4 configuration, if it has one, however it got it.
    pub fn ipv4(self) -> Option<Ipv4Config> {
        lock().stack.ipv4(self.0)
    }

    /// Starts asking for an address by DHCP.
    pub fn start_dhcp(self) -> Result<(), SocketError> {
        let mut xid = [0; 4];
        crate::random::fill(&mut xid);
        with_stack(|stack| stack.start_dhcp(self.0, u32::from_le_bytes(xid), now_ms()))
    }

    /// Waits for an IPv4 address.
    pub fn wait_for_ipv4(self, timeout: Timeout) -> Result<Ipv4Config, SocketError> {
        wait_until(timeout, || self.ipv4())
    }

    /// The best IPv6 address it has so far.
    pub fn ipv6(self) -> Option<Ipv6Addr> {
        lock().stack.ipv6(self.0)
    }

    /// Whether this address is one it has and has finished checking.
    pub fn has_ipv6(self, address: Ipv6Addr) -> bool {
        lock().stack.has_ipv6(self.0, address)
    }

    /// Adds an IPv6 address.
    pub fn add_ipv6(self, address: Ipv6Addr, prefix: u8) -> Result<(), SocketError> {
        with_stack(|stack| stack.add_ipv6(self.0, address, prefix, now_ms()))
    }

    /// Waits for an IPv6 address that passes the test, of those it has by then.
    pub fn wait_for_ipv6(self, timeout: Timeout, wanted: impl Fn(Ipv6Addr) -> bool) -> Result<Ipv6Addr, SocketError> {
        wait_until(timeout, || self.ipv6().filter(|address| wanted(*address)))
    }

    /// Each IPv6 address it has ready for use, into `out`, and how many.
    pub fn ipv6_addresses(self, out: &mut [Ipv6Addr]) -> usize {
        lock().stack.ipv6_addresses(self.0, out)
    }

    /// Starts asking for an address, a prefix to delegate, or both, by DHCPv6, as Zephyr's
    /// `net_dhcpv6_start` does.
    #[cfg(CONFIG_NET_DHCPV6)]
    pub fn start_dhcpv6(self, wanted: Dhcpv6Wanted) -> Result<(), SocketError> {
        let mut random = [0; 12];
        crate::random::fill(&mut random);
        let [a, b, c, d, rest @ ..] = random;
        let xid = u32::from_le_bytes([a, b, c, d]);
        let random = u64::from_le_bytes(rest);
        with_stack(|stack| stack.start_dhcpv6(self.0, wanted, xid, random, now_ms()))
    }

    /// What DHCPv6 has got so far, with its lifetimes as when they end by `time::uptime_millis`.
    #[cfg(CONFIG_NET_DHCPV6)]
    pub fn dhcpv6_lease(self) -> Option<Dhcpv6Lease> {
        lock().stack.dhcpv6_lease(self.0)
    }

    /// Where DHCPv6 is, if it's been started.
    #[cfg(CONFIG_NET_DHCPV6)]
    pub fn dhcpv6_state(self) -> Option<Dhcpv6State> {
        lock().stack.dhcpv6_state(self.0)
    }

    /// Whichever router it's using for IPv6.
    pub fn ipv6_router(self) -> Option<Ipv6Addr> {
        lock().stack.ipv6_router(self.0)
    }

    /// Joins a multicast group, as `net_if_ipv4_maddr_add` or `net_if_ipv6_maddr_add` and IGMP's or MLD's join
    /// do: it's heard from now on, its device lets it in, and IGMP or MLD tells whoever's listening. Joins are
    /// counted, and each wants a [`Interface::leave`].
    pub fn join(self, group: IpAddr) -> Result<(), SocketError> {
        with_stack(|stack| stack.join(self.0, group, now_ms()))
    }

    /// Leaves a group it joined.
    pub fn leave(self, group: IpAddr) -> Result<(), SocketError> {
        with_stack(|stack| stack.leave(self.0, group, now_ms()))
    }

    /// Whether it takes datagrams to this group.
    pub fn hears(self, group: IpAddr) -> bool {
        lock().stack.hears_group(self.0, group)
    }

    /// Its number, as `if_nametoindex` would say less one: what [`socket::UdpSocket::join_multicast`] takes.
    pub fn index(self) -> usize {
        self.0
    }

    /// Sets the most an IP packet sent on it can be, as `net_if_set_mtu` does: 1280 to 1500, or from 576
    /// with no IPv6, or 68 for PPP's, which only carries IPv4.
    pub fn set_mtu(self, mtu: u16) -> Result<(), SocketError> {
        with_stack(|stack| stack.set_mtu(self.0, mtu))
    }

    /// Its MTU.
    pub fn mtu(self) -> u16 {
        lock().stack.mtu(self.0).unwrap_or(0)
    }

    /// Adds a route to `destination`/`prefix` by this interface, through `gateway` or straight to it on this
    /// link, as Zephyr's `net_route_add` and `net_route_ipv4_add` do, or changes the one to that prefix.
    #[cfg(any(CONFIG_NET_IPV4_ROUTE, CONFIG_NET_IPV6_ROUTE))]
    pub fn add_route(self, destination: IpAddr, prefix: u8, gateway: Option<IpAddr>) -> Result<(), SocketError> {
        with_stack(|stack| stack.add_route(destination, prefix, self.0, gateway))
    }

    /// Masquerades what's forwarded out of this interface as its own: Zephyr's NAT with a rule for this output
    /// interface, Linux's `MASQUERADE`.
    #[cfg(CONFIG_NET_IPV4_NAT)]
    pub fn set_masquerade(self, on: bool) -> Result<(), SocketError> {
        with_stack(|stack| stack.set_masquerade(self.0, on))
    }

    /// Where it thinks this address is.
    pub fn neighbour_v4(self, address: Ipv4Addr) -> Option<[u8; 6]> {
        lock().stack.neighbour_v4(self.0, address)
    }

    /// Where it thinks this address is.
    pub fn neighbour_v6(self, address: Ipv6Addr) -> Option<[u8; 6]> {
        lock().stack.neighbour_v6(self.0, address)
    }
}

/// When a [`Timeout`] given to something that takes several steps runs out.
#[derive(Clone, Copy)]
pub(crate) struct Deadline(Option<u64>);

impl Deadline {
    pub(crate) fn new(timeout: Timeout) -> Self {
        Self(match timeout {
            Timeout::NoWait => Some(time::now()),
            Timeout::Forever => None,
            Timeout::Ticks(ticks) => Some(time::now().saturating_add(ticks)),
        })
    }

    /// What's left of it, as a timeout for the next step.
    pub(crate) fn remaining(self) -> Timeout {
        match self.0 {
            None => Timeout::Forever,
            Some(at) => match at.checked_sub(time::now()) {
                None | Some(0) => Timeout::NoWait,
                Some(ticks) => Timeout::Ticks(ticks),
            },
        }
    }

    pub(crate) fn passed(self) -> bool {
        self.0.is_some_and(|at| time::now() >= at)
    }

    /// This, or `ms` from now if that's sooner.
    #[cfg(any(
        CONFIG_MQTT_LIB,
        CONFIG_WEBSOCKET_CLIENT,
        CONFIG_NET_TLS,
        CONFIG_HTTP2_CLIENT,
        CONFIG_HTTP_SERVER_VERSION_2
    ))]
    pub(crate) fn at_most(self, ms: u64) -> Self {
        let at = time::now().saturating_add(time::millis_to_ticks(ms));
        Self(Some(self.0.map_or(at, |end| end.min(at))))
    }
}

/// Looks every little while for something that comes from no socket, until it's there or time runs out.
fn wait_until<T>(timeout: Timeout, check: impl Fn() -> Option<T>) -> Result<T, SocketError> {
    let deadline = Deadline::new(timeout);
    loop {
        if let Some(found) = check() {
            return Ok(found);
        }
        if deadline.passed() {
            return Err(SocketError::TimedOut);
        }
        thread::sleep(2);
    }
}

/// Sends an echo request of `length` bytes, and waits for its answer. Says how long that took, in milliseconds.
pub fn ping(target: IpAddr, length: usize, timeout: Timeout) -> Result<u64, SocketError> {
    start();
    let handle = with_stack(|stack| stack.ping_start(target, length))?;
    match wait_until(timeout, || lock().stack.ping_result(handle)) {
        Ok(milliseconds) => Ok(milliseconds),
        Err(error) => {
            lock().stack.ping_cancel(handle);
            Err(error)
        }
    }
}

/// Adds an Ethernet bridge, an interface with `mac` of its own whose frames go out of its ports, as Zephyr's
/// bridge interface. Its ports are added by [`Interface::bridge_add_port`]. They have to be devices that take in
/// every frame, whoever it's for, as virtio-net does: nothing here asks a device for promiscuous mode.
#[cfg(CONFIG_NET_ETHERNET_BRIDGE)]
pub fn add_bridge(mac: [u8; 6]) -> Result<Interface, SocketError> {
    start();
    with_stack(|stack| stack.add_bridge(mac, now_ms())).map(Interface)
}

/// How many Ethernet addresses the bridge knows the port of.
#[cfg(CONFIG_NET_ETHERNET_BRIDGE)]
pub fn bridge_known() -> usize {
    lock().stack.bridge_known(now_ms())
}

/// Takes away the route to a prefix, and says whether there was one.
#[cfg(any(CONFIG_NET_IPV4_ROUTE, CONFIG_NET_IPV6_ROUTE))]
pub fn remove_route(destination: IpAddr, prefix: u8) -> bool {
    with_stack(|stack| stack.remove_route(destination, prefix))
}

/// How many flows the NAT is tracking.
#[cfg(CONFIG_NET_IPV4_NAT)]
pub fn nat_flows() -> usize {
    lock().stack.nat_flows(now_ms())
}

/// Stops the capture [`socket::UdpSocket::capture`] started.
#[cfg(CONFIG_NET_CAPTURE)]
pub fn capture_stop() {
    with_stack(|stack| stack.capture_stop());
}

/// The path MTU learned to `destination` from ICMP's fragmentation needed or ICMPv6's packet too big, if it's
/// less than its interface's and hasn't been forgotten: Zephyr's `net_pmtu_get_mtu`.
#[cfg(any(CONFIG_NET_IPV4_PMTU, CONFIG_NET_IPV6_PMTU))]
pub fn path_mtu(destination: IpAddr) -> Option<u16> {
    lock().stack.path_mtu(destination, now_ms())
}

/// Everything counted so far.
pub fn stats() -> Stats {
    lock().stack.stats()
}

/// The first DNS server that anything has told this host about.
pub fn dns_server() -> Option<IpAddr> {
    lock().stack.dns_server()
}

/// How many TCP sockets are in use, including those closed and not yet finished.
#[cfg(CONFIG_NET_TCP)]
pub fn tcp_sockets_in_use() -> usize {
    lock().stack.tcp_in_use()
}
