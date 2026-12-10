//! An Ethernet bridge between two of Linux's hosts on one subnet: `tools/net_peer/bridge_peer.py` has the run's
//! namespace on one tap device and a second namespace on the other, and this image bridges the two virtio-net
//! devices, with an address of its own on the bridge. Linux's hosts then find each other by ARP and neighbour
//! discovery through it, ping, and carry TCP, as if on one wire, and reach the bridge itself.
#![no_std]
#![no_main]

use core::fmt::Write;
use core::net::{IpAddr, Ipv4Addr, SocketAddr};
use hermes::net::Ipv4Config;
use hermes::net::socket::{SocketError, UdpSocket};
use hermes::time::Timeout;

const BRIDGE_MAC: [u8; 6] = [0x52, 0x54, 0x00, 0x12, 0x34, 0x58];
const BRIDGE_IP: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 2);
const PEER: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 1);
const LONG: Timeout = Timeout::from_millis(240_000);

struct Reply {
    bytes: [u8; 64],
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
    fn two_linux_hosts_are_on_one_wire_through_it() {
        let first = hermes::net::attach("eth0").unwrap();
        let second = hermes::net::attach("eth1").unwrap();
        let bridge = hermes::net::add_bridge(BRIDGE_MAC).unwrap();
        bridge.bridge_add_port(first).unwrap();
        bridge.bridge_add_port(second).unwrap();
        bridge.set_ipv4(Some(Ipv4Config { address: BRIDGE_IP, prefix: 24, gateway: None, dns: None })).unwrap();
        assert_eq!(bridge.mac(), BRIDGE_MAC);

        let control = UdpSocket::bind(SocketAddr::new(IpAddr::V4(BRIDGE_IP), 7001)).unwrap();
        let peer = SocketAddr::new(IpAddr::V4(PEER), 7000);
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
            let mut reply = Reply { bytes: [0; 64], length: 0 };
            match &command[..count] {
                b"stats" => {
                    let _ = write!(reply, "stats {} {}", hermes::net::stats().bridged, hermes::net::bridge_known());
                }
                b"done" => {
                    control.send_to(b"bye", peer, LONG).unwrap();
                    control.flush(LONG).unwrap();
                    hermes::println!("HERMES-BRIDGE-DONE");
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

hermes::ktest_main!("net_bridge");
