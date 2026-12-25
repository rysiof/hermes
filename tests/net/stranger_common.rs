// What the `*_stranger` tests share: the image at 192.0.2.2 and 2001:db8::2 on the run's tap device, and what it says to
// the peer program there, which tools/net_peer/stranger.py has the other end of.

use core::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use hermes::net::socket::UdpSocket;
use hermes::time::Timeout;

/// However slow the machine's being: it's what a test fails after.
const LONG: Timeout = Timeout::from_millis(60_000);
const PEER: IpAddr = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1));
#[allow(dead_code)]
const PEER6: IpAddr = IpAddr::V6(Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 1));
const OURS6: Ipv6Addr = Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 2);

/// Gives the interface its IPv6 address.
fn add_ipv6(interface: hermes::net::Interface) {
    interface.add_ipv6(OURS6, 64).unwrap();
    interface.wait_for_ipv6(LONG, |address| address == OURS6).unwrap();
}

/// Both addresses, by hand, the first time. Each case begins with this and finishes with [`ended`], as they run in
/// whatever order the linker has put them.
#[allow(dead_code)]
fn start() {
    static STARTED: AtomicBool = AtomicBool::new(false);
    if STARTED.swap(true, Ordering::Relaxed) {
        return;
    }
    let interface = hermes::net::attach("eth0").unwrap();
    interface
        .set_ipv4(Some(hermes::net::Ipv4Config {
            address: Ipv4Addr::new(192, 0, 2, 2),
            prefix: 24,
            gateway: None,
            dns: Some(Ipv4Addr::new(192, 0, 2, 1)),
        }))
        .unwrap();
    add_ipv6(interface);
    // Whoever it is may still be starting.
    tell(format_args!("hello"));
}

/// Says something to the peer, until it's answered `ok`.
fn tell(words: core::fmt::Arguments<'_>) {
    static NUMBER: AtomicU32 = AtomicU32::new(0);
    let number = NUMBER.fetch_add(1, Ordering::Relaxed);
    let message = alloc::format!("{number} {words}");
    let wanted = alloc::format!("{number} ok");
    let socket = UdpSocket::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0)).unwrap();
    let mut answer = [0; 64];
    for _ in 0..60 {
        socket
            .send_to(message.as_bytes(), SocketAddr::new(PEER, 7000), LONG)
            .unwrap();
        if let Ok((count, _)) = socket.recv_from(&mut answer, Timeout::from_millis(1000)) {
            assert_eq!(core::str::from_utf8(&answer[..count]), Ok(wanted.as_str()));
            return;
        }
    }
    panic!("the peer never answered {message:?}");
}

/// Tells the peer there's no more to come, at the end of the last of this many cases.
fn ended(cases: u32) {
    static ENDED: AtomicU32 = AtomicU32::new(0);
    if ENDED.fetch_add(1, Ordering::Relaxed) + 1 == cases {
        tell(format_args!("done"));
    }
}
