//! VLANs against Linux's: `tools/net_peer/vlan_peer.py` makes 802.1Q interfaces of VLANs 10, 20 and 30 on the
//! run's tap device, and this image has interfaces on 10 and 20 alone, over the same virtio-net device. Linux's
//! sockets on each VLAN have this echo them (IPv4 on port 7, IPv6 on 8), which they can only hear back if the image tagged its answers for
//! that VLAN; and what Linux sends on VLAN 30 is dropped here, and counted.
#![no_std]
#![no_main]

use core::fmt::Write;
use core::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use hermes::net::Ipv4Config;
use hermes::net::socket::{SocketError, UdpSocket};
use hermes::time::Timeout;

const UNTAGGED: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 2);
const PEER: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 1);
const VLAN10: Ipv4Addr = Ipv4Addr::new(198, 18, 10, 2);
const VLAN20: Ipv4Addr = Ipv4Addr::new(198, 18, 20, 2);
const VLAN10_V6: Ipv6Addr = Ipv6Addr::new(0x2001, 0xdb8, 0x10, 0, 0, 0, 0, 2);
const LONG: Timeout = Timeout::from_millis(240_000);

fn echo(socket: &UdpSocket) {
    let mut buffer = [0; 1500];
    while let Ok((count, from)) = socket.recv_from(&mut buffer, Timeout::NoWait) {
        let _ = socket.send_to(&buffer[..count], from, Timeout::from_millis(1000));
    }
}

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
    fn linux_hears_each_vlan_answered_on_its_own() {
        let device = hermes::net::attach("eth0").unwrap();
        let ipv4 = |address| Some(Ipv4Config { address, prefix: 24, gateway: None, dns: None });
        device.set_ipv4(ipv4(UNTAGGED)).unwrap();
        let ten = device.add_vlan(10).unwrap();
        let twenty = device.add_vlan(20).unwrap();
        assert_eq!((ten.vlan(), twenty.vlan(), device.vlan()), (Some(10), Some(20), None));
        assert_eq!(ten.mac(), device.mac());
        assert_eq!(ten.mtu(), 1496);
        ten.set_ipv4(ipv4(VLAN10)).unwrap();
        twenty.set_ipv4(ipv4(VLAN20)).unwrap();
        ten.add_ipv6(VLAN10_V6, 64).unwrap();
        ten.wait_for_ipv6(Timeout::from_millis(10_000), |_| ten.has_ipv6(VLAN10_V6)).unwrap();

        let echo4 = UdpSocket::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 7)).unwrap();
        let echo6 = UdpSocket::bind(SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 8)).unwrap();
        let control = UdpSocket::bind(SocketAddr::new(IpAddr::V4(UNTAGGED), 7001)).unwrap();
        let peer = SocketAddr::new(IpAddr::V4(PEER), 7000);
        let mut command = [0; 64];
        let mut heard = false;
        let mut last_hello = None;
        loop {
            echo(&echo4);
            echo(&echo6);
            if !heard && last_hello.is_none_or(|at| hermes::time::uptime_millis() - at > 500) {
                control.send_to(b"hello", peer, LONG).unwrap();
                last_hello = Some(hermes::time::uptime_millis());
            }
            let count = match control.recv_from(&mut command, Timeout::from_millis(5)) {
                Ok((count, _)) => count,
                Err(SocketError::TimedOut) => continue,
                Err(error) => panic!("control: {error:?}"),
            };
            heard = true;
            let mut reply = Reply { bytes: [0; 64], length: 0 };
            match &command[..count] {
                b"stats" => {
                    let stats = hermes::net::stats();
                    let _ = write!(reply, "stats {}", stats.vlan_unknown);
                }
                b"done" => {
                    control.send_to(b"bye", peer, LONG).unwrap();
                    control.flush(LONG).unwrap();
                    hermes::println!("HERMES-VLAN-DONE");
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

hermes::ktest_main!("net_vlan");
