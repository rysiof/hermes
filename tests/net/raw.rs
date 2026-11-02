//! A real device, with the far end being no stack at all: `tools/net_peer`'s `RawPeer`, on QEMU's socket netdev,
//! which writes frames out by hand and checks what comes back with arithmetic of its own, then sends garbage,
//! then a flood. What's asserted about ARP and ICMP is on that side, and fails the run if not so.
#![no_std]
#![no_main]

use core::net::{IpAddr, Ipv4Addr, SocketAddr};
use core::sync::atomic::{AtomicU32, Ordering};
use hermes::net::Ipv4Config;
use hermes::net::socket::UdpSocket;
use hermes::sync::Semaphore;
use hermes::time::Timeout;

const LONG: Timeout = Timeout::from_millis(120_000);
const OUR_IP: Ipv4Addr = Ipv4Addr::new(192, 168, 77, 2);
const THEIR_IP: Ipv4Addr = Ipv4Addr::new(192, 168, 77, 1);
const ECHO_PORT: u16 = 9000;
const SINK_PORT: u16 = 9001;

static ECHOED: AtomicU32 = AtomicU32::new(0);
static GOT_SECOND: Semaphore = Semaphore::new(0, 1);
static WORK_DONE: Semaphore = Semaphore::new(0, 1);

fn echoes() {
    let socket = UdpSocket::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), ECHO_PORT)).unwrap();
    let mut buffer = [0; 256];
    loop {
        let (count, from) = socket.recv_from(&mut buffer, Timeout::Forever).unwrap();
        assert_eq!(from.ip(), IpAddr::V4(THEIR_IP));
        // Garbage that happens to make it this far is echoed too: it's the peer that's looking for what it wants.
        socket.send_to(&buffer[..count], from, LONG).unwrap();
        ECHOED.fetch_add(1, Ordering::Relaxed);
        if &buffer[..count] == b"second" {
            GOT_SECOND.give();
        }
    }
}

fn worker() {
    let mut state = 1u32;
    for _ in 0..20_000_000 {
        state = core::hint::black_box(state.wrapping_mul(31).wrapping_add(7));
    }
    WORK_DONE.give();
}

hermes::thread!(ECHOES, stack = 16384, priority = 15, echoes);
hermes::thread!(WORKER, stack = 4096, priority = 25, worker);

hermes::ktest! {
    fn it_answers_a_stack_written_by_hand_and_survives_all_it_sends() {
        let interface = hermes::net::attach("eth0").unwrap();
        interface
            .set_ipv4(Some(Ipv4Config {
                address: OUR_IP,
                prefix: 24,
                gateway: None,
                dns: None,
            }))
            .unwrap();
        ECHOES.start();
        // The peer's script: ARP, then ICMP, then UDP, then thousands of malformed frames, then UDP again.
        GOT_SECOND.take(LONG).unwrap();
        let stats = hermes::net::stats();
        assert!(stats.malformed > 100, "{}", stats.malformed);
        assert!(stats.frames_in > 1000, "{}", stats.frames_in);
        assert!(stats.echo_requests > 0);
    }

    fn a_real_flood_on_a_real_device_doesnt_starve_anything() {
        // There's a socket for what it's sending, which is never read, so its queue fills up as well.
        let _sink = UdpSocket::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), SINK_PORT)).unwrap();
        let before = hermes::net::stats().frames_in;
        WORKER.start();
        WORK_DONE.take(LONG).unwrap();
        // It only takes some to show it was happening: there's no saying how many, on a host this busy.
        hermes::thread::sleep(50);
        let during = hermes::net::stats().frames_in - before;
        hermes::println!("HERMES-RAW-STOP");
        assert!(during > 0, "no flood came");
    }
}

hermes::ktest_main!("net_raw");
