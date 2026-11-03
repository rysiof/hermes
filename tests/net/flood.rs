//! An endless flood, with nothing at all for it to be held up by: a device that always has another frame. If
//! the stack's thread can be kept busy by that then a thread of lower priority never finishes this, and the run
//! times out, however fast or slow the host is. That's why this isn't on the simulator, where time only passes
//! with everything asleep, and so there's no thread to compete with and no such thing as being busy.
#![no_std]
#![no_main]

use core::net::{IpAddr, Ipv4Addr, SocketAddr};
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use hermes::net::socket::{TcpListener, TcpStream, UdpSocket};
use hermes::net::{Ipv4Config, Interface};
use hermes::sync::Semaphore;
use hermes::time::Timeout;
use hermes_drivers::ethernet::{Ethernet, EthernetError};
use hermes_kcore::net::wire::{self, Ipv4Write};

const OUR_MAC: [u8; 6] = [2, 0, 0, 0, 0, 1];
const THEIR_MAC: [u8; 6] = [2, 0, 0, 0, 0, 2];
const OUR_IP: Ipv4Addr = Ipv4Addr::new(10, 1, 1, 1);
const THEIR_IP: Ipv4Addr = Ipv4Addr::new(10, 1, 1, 2);
const PORT: u16 = 5000;
const FRAME: usize = wire::ETHERNET_HEADER + wire::IPV4_HEADER + wire::UDP_HEADER + 32;
const LONG: Timeout = Timeout::from_millis(120_000);

/// A valid datagram, to a socket that's there, every time anyone asks. It keeps count.
struct Flood {
    on: AtomicBool,
    taken: AtomicU32,
}

fn flood_frame() -> [u8; FRAME] {
    let mut frame = [0; FRAME];
    wire::write_ethernet(&mut frame, OUR_MAC, THEIR_MAC, wire::ETHERTYPE_IPV4);
    let transport = wire::ETHERNET_HEADER + wire::IPV4_HEADER;
    wire::write_ipv4(
        &mut frame[wire::ETHERNET_HEADER..],
        &Ipv4Write {
            src: THEIR_IP,
            dst: OUR_IP,
            protocol: wire::PROTO_UDP,
            ttl: 64,
            id: 1,
            dont_fragment: true,
            more_fragments: false,
            fragment_offset: 0,
            payload_len: FRAME - transport,
        },
    );
    wire::write_udp(&mut frame[transport..], IpAddr::V4(THEIR_IP), IpAddr::V4(OUR_IP), 1, PORT);
    frame
}

impl Ethernet for Flood {
    fn mac_address(&self) -> [u8; 6] {
        OUR_MAC
    }

    fn link_up(&self) -> bool {
        true
    }

    fn send(&self, _frame: &[u8]) -> Result<(), EthernetError> {
        Ok(())
    }

    fn receive(&self, buffer: &mut [u8]) -> Result<Option<usize>, EthernetError> {
        if !self.on.load(Ordering::Relaxed) {
            return Ok(None);
        }
        self.taken.fetch_add(1, Ordering::Relaxed);
        buffer[..FRAME].copy_from_slice(&flood_frame());
        Ok(Some(FRAME))
    }
}

static FLOOD: Flood = Flood {
    on: AtomicBool::new(false),
    taken: AtomicU32::new(0),
};

fn interface() -> Interface {
    static UP: AtomicBool = AtomicBool::new(false);
    if UP.swap(true, Ordering::Relaxed) {
        return hermes::net::interface(0).unwrap();
    }
    let interface = hermes::net::attach_device(&FLOOD).unwrap();
    interface
        .set_ipv4(Some(Ipv4Config {
            address: OUR_IP,
            prefix: 24,
            gateway: None,
            dns: None,
        }))
        .unwrap();
    interface
}

static WORK_DONE: Semaphore = Semaphore::new(0, 4);
static WORK_LEFT: AtomicU32 = AtomicU32::new(0);

/// A thread of low priority, with something to get through, that it can only do with the CPU to itself.
fn worker() {
    let mut state = 1u32;
    for _ in 0..20_000_000 {
        state = core::hint::black_box(state.wrapping_mul(31).wrapping_add(7));
    }
    WORK_LEFT.fetch_sub(1, Ordering::Relaxed);
    WORK_DONE.give();
}

hermes::thread!(LOW_PRIORITY, stack = 4096, priority = 25, worker);
hermes::thread!(LOWEST_PRIORITY, stack = 4096, priority = 28, worker);

hermes::ktest! {
    fn a_flood_doesnt_keep_a_lower_priority_thread_from_finishing() {
        let _ = interface();
        let socket = UdpSocket::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), PORT)).unwrap();
        let before = FLOOD.taken.load(Ordering::Relaxed);
        FLOOD.on.store(true, Ordering::Relaxed);
        WORK_LEFT.store(2, Ordering::Relaxed);
        LOW_PRIORITY.start();
        LOWEST_PRIORITY.start();
        WORK_DONE.take(LONG).unwrap();
        WORK_DONE.take(LONG).unwrap();
        assert_eq!(WORK_LEFT.load(Ordering::Relaxed), 0);
        let during = FLOOD.taken.load(Ordering::Relaxed) - before;
        // So that it really was going on all that time: the thread was busy with it.
        assert!(during > u32::from(hermes_config::NET_RX_BUDGET as u16), "{during} frames in all");
        // And all of it has been dealt with, whatever couldn't fit in the socket's queue being counted.
        let mut out = [0; 64];
        let (count, from) = socket.recv_from(&mut out, LONG).unwrap();
        assert_eq!(count, 32);
        assert_eq!(from, SocketAddr::new(IpAddr::V4(THEIR_IP), 1));
        FLOOD.on.store(false, Ordering::Relaxed);
    }

    fn sockets_still_work_during_a_flood() {
        let _ = interface();
        FLOOD.on.store(true, Ordering::Relaxed);
        // On loopback, so that it's only the flood in the way, and with timeouts long enough that
        // only never getting a turn would make this fail.
        let listener = TcpListener::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 7000), 1).unwrap();
        let mut client = TcpStream::connect(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 7000), LONG).unwrap();
        let (mut server, _) = listener.accept(LONG).unwrap();
        let data = [0x5a; 4096];
        let mut got = [0; 4096];
        for _ in 0..20 {
            client.write_all(&data, LONG).unwrap();
            assert_eq!(server.read_full(&mut got, LONG), Ok(data.len()));
            assert_eq!(got, data);
        }
        FLOOD.on.store(false, Ordering::Relaxed);
    }

    fn a_flood_is_counted() {
        let _ = interface();
        let stats = hermes::net::stats();
        assert!(stats.frames_in > 0);
        assert!(stats.udp_queue_full > 0, "the queue has to have filled up");
    }
}

hermes::ktest_main!("net_flood");
