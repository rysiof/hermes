//! Path MTU discovery with Linux as the router: `tools/net_peer/pmtu_peer.py` makes the run's namespace a
//! router, between the tap device and a link of 1280 bytes to a second namespace, whose echo servers say they
//! take 1460-byte segments. What this image sends there whole doesn't fit, and Linux's router says so with
//! ICMP's fragmentation needed and ICMPv6's packet too big; TCP of both versions and IPv6's long datagrams only
//! get through if this image takes those in.
#![no_std]
#![no_main]

use core::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use hermes::net::socket::{SocketError, TcpStream, UdpSocket};
use hermes::net::Ipv4Config;
use hermes::time::Timeout;

const OURS: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 2);
const ROUTER: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 1);
const OURS_V6: Ipv6Addr = Ipv6Addr::new(0x2001, 0xdb8, 1, 0, 0, 0, 0, 2);
const ROUTER_V6: Ipv6Addr = Ipv6Addr::new(0x2001, 0xdb8, 1, 0, 0, 0, 0, 1);
const FAR: Ipv4Addr = Ipv4Addr::new(198, 51, 100, 1);
const FAR_V6: Ipv6Addr = Ipv6Addr::new(0x2001, 0xdb8, 2, 0, 0, 0, 0, 1);
const LONG: Timeout = Timeout::from_millis(60_000);

fn echo_through(far: IpAddr, port: u16) {
    let mut stream = TcpStream::connect(SocketAddr::new(far, port), LONG).unwrap();
    let data: [u8; 3000] = core::array::from_fn(|i| (i * 7 + i / 251) as u8);
    let mut back = [0; 3000];
    for round in 0..8 {
        stream.write_all(&data, LONG).unwrap();
        assert_eq!(stream.read_full(&mut back, LONG), Ok(back.len()), "round {round}");
        assert!(back == data, "round {round}");
    }
    hermes::println!("TCP to {} and back, path MTU {:?}", far, hermes::net::path_mtu(far));
}

/// Says `word` to the peer until it says `answer`. The last word above all can be lost without that: flushing only
/// hands it to the device, and QEMU can be gone before it has sent it.
fn say(control: &UdpSocket, word: &[u8], answer: &[u8]) {
    let mut heard = [0; 64];
    loop {
        control
            .send_to(word, SocketAddr::new(IpAddr::V4(ROUTER), 7000), LONG)
            .unwrap();
        match control.recv_from(&mut heard, Timeout::from_millis(500)) {
            Ok((count, _)) if &heard[..count] == answer => return,
            Ok(_) | Err(SocketError::TimedOut) => {}
            Err(error) => panic!("control: {error:?}"),
        }
    }
}

hermes::ktest! {
    fn what_linux_says_is_too_big_is_sent_smaller() {
        let interface = hermes::net::attach("eth0").unwrap();
        let config = Ipv4Config { address: OURS, prefix: 24, gateway: Some(ROUTER), dns: None };
        interface.set_ipv4(Some(config)).unwrap();
        interface.add_ipv6(OURS_V6, 64).unwrap();
        let far6 = Ipv6Addr::new(0x2001, 0xdb8, 2, 0, 0, 0, 0, 0);
        interface.add_route(IpAddr::V6(far6), 64, Some(IpAddr::V6(ROUTER_V6))).unwrap();
        interface.wait_for_ipv6(Timeout::from_millis(10_000), |_| interface.has_ipv6(OURS_V6)).unwrap();
        // Until the peer's ready, its servers aren't.
        let control = UdpSocket::bind(SocketAddr::new(IpAddr::V4(OURS), 7001)).unwrap();
        say(&control, b"hello", b"ready");

        echo_through(IpAddr::V4(FAR), 6000);
        assert_eq!(hermes::net::path_mtu(IpAddr::V4(FAR)), Some(1280));
        echo_through(IpAddr::V6(FAR_V6), 6001);
        assert_eq!(hermes::net::path_mtu(IpAddr::V6(FAR_V6)), Some(1280));

        // IPv6's long datagrams: the first is too big, and those after go in pieces that fit.
        let socket = UdpSocket::bind(SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 0)).unwrap();
        let mut buffer = [0; 64];
        let mut answered = false;
        for _ in 0..20 {
            socket.send_to(&[0x5a; 1400], SocketAddr::new(IpAddr::V6(FAR_V6), 6002), LONG).unwrap();
            if let Ok((count, _)) = socket.recv_from(&mut buffer, Timeout::from_millis(500)) {
                assert_eq!(&buffer[..count], b"1400");
                answered = true;
                break;
            }
        }
        assert!(answered, "a 1400-byte datagram never got there");
        say(&control, b"done", b"bye");
    }
}

hermes::ktest_main!("net_pmtu");
