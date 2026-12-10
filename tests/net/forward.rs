//! A router between two of Linux's networks: `tools/net_peer/forward_peer.py` has the run's namespace on one
//! tap device and a second namespace on the other, each with Linux's whole stack, and routes from each to the
//! other through this image. Linux's own sockets then send through it, read the TTL and hop limit that
//! arrive, hear its ICMP and ICMPv6 errors on their error queues as Linux understands them, follow its routes
//! to a network behind a gateway, carry TCP across it, learn the path's MTU from it, and go through its NAT.
//! The image only configures, and answers commands on a control port: the forwarding is all the stack's.
#![no_std]
#![no_main]

use core::fmt::Write;
use core::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use hermes::net::Ipv4Config;
use hermes::net::socket::{SocketError, UdpSocket};
use hermes::time::Timeout;

const INSIDE_MAC: [u8; 6] = [0x52, 0x54, 0x00, 0x12, 0x34, 0x56];
const INSIDE_V4: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 2);
const OUTSIDE_V4: Ipv4Addr = Ipv4Addr::new(198, 51, 100, 2);
const INSIDE_V6: Ipv6Addr = Ipv6Addr::new(0x2001, 0xdb8, 1, 0, 0, 0, 0, 2);
const OUTSIDE_V6: Ipv6Addr = Ipv6Addr::new(0x2001, 0xdb8, 2, 0, 0, 0, 0, 2);
/// The far namespace, as the gateway to a network behind it, of each version.
const GATEWAY_V4: Ipv4Addr = Ipv4Addr::new(198, 51, 100, 1);
const GATEWAY_V6: Ipv6Addr = Ipv6Addr::new(0x2001, 0xdb8, 2, 0, 0, 0, 0, 1);
const BEHIND_V4: Ipv4Addr = Ipv4Addr::new(203, 0, 113, 0);
const BEHIND_V6: Ipv6Addr = Ipv6Addr::new(0x2001, 0xdb8, 9, 0, 0, 0, 0, 0);
const PEER: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 1);
const CONTROL: u16 = 7001;
const PEER_CONTROL: u16 = 7000;
const LONG: Timeout = Timeout::from_millis(240_000);

struct Reply {
    bytes: [u8; 160],
    length: usize,
}

impl Write for Reply {
    fn write_str(&mut self, text: &str) -> core::fmt::Result {
        let end = (self.length + text.len()).min(self.bytes.len());
        self.bytes[self.length..end].copy_from_slice(&text.as_bytes()[..end - self.length]);
        self.length = end;
        Ok(())
    }
}

hermes::ktest! {
    fn linux_on_both_sides_talks_through_it() {
        let first = hermes::net::attach("eth0").unwrap();
        let second = hermes::net::attach("eth1").unwrap();
        // Which device QEMU put where is by its MAC address, whatever order they're found in.
        let (inside, outside) = if first.mac() == INSIDE_MAC { (first, second) } else { (second, first) };
        assert_eq!(inside.mac(), INSIDE_MAC);
        for (interface, address) in [(inside, INSIDE_V4), (outside, OUTSIDE_V4)] {
            let config = Ipv4Config { address, prefix: 24, gateway: None, dns: None };
            interface.set_ipv4(Some(config)).unwrap();
        }
        inside.add_ipv6(INSIDE_V6, 64).unwrap();
        outside.add_ipv6(OUTSIDE_V6, 64).unwrap();
        outside.add_route(IpAddr::V4(BEHIND_V4), 24, Some(IpAddr::V4(GATEWAY_V4))).unwrap();
        outside.add_route(IpAddr::V6(BEHIND_V6), 48, Some(IpAddr::V6(GATEWAY_V6))).unwrap();
        for (interface, address) in [(inside, INSIDE_V6), (outside, OUTSIDE_V6)] {
            interface.wait_for_ipv6(Timeout::from_millis(10_000), |_| interface.has_ipv6(address)).unwrap();
        }
        hermes::println!("routing between {:?} and {:?}", inside.index(), outside.index());

        let control = UdpSocket::bind(SocketAddr::new(IpAddr::V4(INSIDE_V4), CONTROL)).unwrap();
        let peer = SocketAddr::new(IpAddr::V4(PEER), PEER_CONTROL);
        let mut command = [0; 64];
        let mut heard = false;
        let mut last_hello = None;
        loop {
            if !heard && last_hello.is_none_or(|at| hermes::time::uptime_millis() - at > 500) {
                control.send_to(b"hello", peer, LONG).unwrap();
                last_hello = Some(hermes::time::uptime_millis());
            }
            let count = match control.recv_from(&mut command, Timeout::from_millis(50)) {
                Ok((count, _)) => count,
                Err(SocketError::TimedOut) => continue,
                Err(error) => panic!("control: {error:?}"),
            };
            heard = true;
            let text = core::str::from_utf8(&command[..count]).unwrap_or("");
            let mut words = text.split(' ');
            let mut reply = Reply { bytes: [0; 160], length: 0 };
            match (words.next(), words.next()) {
                (Some("stats"), _) => {
                    let stats = hermes::net::stats();
                    let _ = write!(
                        reply,
                        "stats {} {} {} {}",
                        stats.forwarded,
                        stats.forward_dropped,
                        stats.ttl_exceeded,
                        hermes::net::nat_flows()
                    );
                }
                (Some("mtu"), Some(mtu)) => {
                    let _ = write!(reply, "mtu {:?}", outside.set_mtu(mtu.parse().unwrap()));
                }
                (Some("nat"), Some(on)) => {
                    let _ = write!(reply, "nat {:?}", outside.set_masquerade(on == "on"));
                }
                (Some("done"), _) => {
                    control.send_to(b"bye", peer, LONG).unwrap();
                    control.flush(LONG).unwrap();
                    hermes::println!("HERMES-FORWARD-DONE");
                    return;
                }
                _ => {
                    let _ = write!(reply, "what?");
                }
            }
            control.send_to(&reply.bytes[..reply.length], peer, LONG).unwrap();
        }
    }
}

hermes::ktest_main!("net_forward");
