//! PPP straight on the modem UART, against `tools/modem_peer/ppp.py` on QEMU's second serial port: our
//! own Python PPP, written from RFCs 1661, 1662, 1332, 1334 and 1994. `ppp_linux.rs` is against Linux's pppd. It asks
//! for CHAP, gives 10.64.0.2 by IPCP's Nak, answers pings and UDP's echo port, and sends one frame with a bad
//! FCS that this end must not answer. The link's ended and started again. What the peer saw is judged by the
//! runner after.
#![no_std]
#![no_main]

use core::net::{IpAddr, Ipv4Addr, SocketAddr};
use core::sync::atomic::{AtomicBool, Ordering};
use hermes::net::Interface;
use hermes::net::ppp::{self, Phase};
use hermes::net::socket::UdpSocket;
use hermes::time::Timeout;

const LONG: Timeout = Timeout::from_millis(60_000);
const LOCAL: Ipv4Addr = Ipv4Addr::new(10, 64, 0, 2);
const PEER: Ipv4Addr = Ipv4Addr::new(10, 64, 0, 1);

static UP: AtomicBool = AtomicBool::new(false);

/// The link, brought up the first time and just looked at after: cases run in whatever order the linker
/// put them.
fn link() -> Interface {
    let line = hermes::modem::uart::open().unwrap();
    if !UP.swap(true, Ordering::Relaxed) {
        let interface = ppp::start(line, b"hermes", b"secret").unwrap();
        let link = ppp::wait_up(LONG).unwrap();
        assert_eq!(link.local, LOCAL);
        assert_eq!(link.peer, PEER);
        assert_eq!(link.dns, Some(Ipv4Addr::new(10, 64, 0, 53)));
        return interface;
    }
    ppp::wait_up(LONG).unwrap();
    hermes::net::interface(0).unwrap()
}

hermes::ktest! {
    fn the_link_comes_up_with_an_address_from_ipcp() {
        let interface = link();
        let config = interface.wait_for_ipv4(LONG).unwrap();
        assert_eq!((config.address, config.prefix, config.gateway), (LOCAL, 32, Some(PEER)));
        assert_eq!(ppp::phase().0, Phase::Network);
    }

    fn a_ping_of_the_far_end() {
        link();
        let rtt = hermes::net::ping(IpAddr::V4(PEER), 56, LONG).unwrap();
        hermes::println!("ping 10.64.0.1: {} ms", rtt);
    }

    fn udp_echoed_by_the_far_end_with_every_byte_value() {
        link();
        let socket = UdpSocket::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0)).unwrap();
        let echo = SocketAddr::new(IpAddr::V4(PEER), 7);
        // Every byte value, flags and escapes and control characters among them, then something long.
        let mut all = [0u8; 256];
        for (i, b) in all.iter_mut().enumerate() {
            *b = i as u8;
        }
        let mut long = [0u8; 1400];
        for (i, b) in long.iter_mut().enumerate() {
            *b = (i * 7 + 0x7d) as u8;
        }
        for message in [&all[..], &long[..], b"hello over ppp"] {
            socket.send_to(message, echo, LONG).unwrap();
            let mut back = [0u8; 1500];
            let (length, from) = socket.recv_from(&mut back, LONG).unwrap();
            assert_eq!(from, echo);
            assert_eq!(&back[..length], message);
        }
    }

    fn lcp_echoes_are_answered_and_a_bad_fcs_is_dropped() {
        link();
        // The peer sends a corrupted frame once IPCP's open; wait for LCP's own echoes to be answered too.
        for _ in 0..100 {
            let stats = ppp::stats();
            if stats.bad_fcs >= 1 && stats.echo_replies >= 2 {
                break;
            }
            hermes::thread::sleep(100);
        }
        let stats = ppp::stats();
        hermes::println!("ppp: {} good frames, {} bad FCS, {} echo replies", stats.good_frames, stats.bad_fcs, stats.echo_replies);
        assert!(stats.bad_fcs >= 1, "the peer's bad frame wasn't seen as one");
        assert!(stats.echo_replies >= 2);
        assert_eq!(hermes::modem::uart::overruns(), 0);
    }

    fn the_link_ends_politely_and_comes_back() {
        link();
        ppp::stop(LONG).unwrap();
        assert_eq!(ppp::phase(), (Phase::Dead, None));
        assert_eq!(hermes::net::interface(0).unwrap().ipv4(), None);
        let line = hermes::modem::uart::open().unwrap();
        ppp::start(line, b"hermes", b"secret").unwrap();
        assert_eq!(ppp::wait_up(LONG).unwrap().local, LOCAL);
    }
}

hermes::ktest_main!("cellular_ppp");
